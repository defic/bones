//! Fuzz-ish: a batch of hostile Lua snippets through BOTH script paths — the replicated console
//! (`eval_chunk`) and the plugin runners (one plugin per snippet, run as an Update system) — must
//! never panic and never hang. Each one either works or comes back as a Lua error, and the engine
//! keeps working afterwards. Also checks the `catch_unwind` backstop turns a Rust panic inside a
//! script call into a Lua error (native only — wasm builds are `panic = "abort"`).
//! Own test binary: the runner half uses the process-global embedded source slot.

use std::time::{Duration, Instant};

use bones_ecs::prelude::*;
use bones_scripting::embedded::{
    eval_chunk, install_lua_runners, plugins_for_session, push_active_source,
};
use bones_scripting::lua::{bindings, piccolo, CtxExt, LuaEngine};

#[derive(HasSchema, Clone, Default, Debug)]
#[repr(C)]
struct Target {
    health: u32,
    small: u8,
    speed: f32,
    list: SVec<u32>,
}

#[derive(HasSchema, Clone, Default, Debug)]
#[repr(C)]
struct Heartbeat {
    n: u32,
}

/// Each snippet is a statement chunk (expressions are written as `return <expr>`).
fn hostile() -> Vec<String> {
    let mut v: Vec<String> = [
        // runaway control flow
        "while true do end",
        "repeat until false",
        "for i = 1, math.huge do end",
        "for i = 1, math.maxinteger do end",
        "for i = math.mininteger, math.maxinteger do end",
        "for i = 10, 1, 0 do end",
        "for i = 0, 1, 0.0 do end",
        "::a:: goto a",
        "local function f() return f() end return f()",
        "local function f() return 1 + f() end return f()",
        "local function f(...) return f(1, ...) end return f()",
        // memory amplification
        "local s = 'x' while true do s = s .. s end",
        "local s = 'x' for i = 1, 64 do s = s .. s end",
        "local t = {} for i = 1, 1e9 do t[i] = i end",
        "local t, i = {}, 0 while true do i = i + 1 t[i] = 'abc' .. i end",
        "local t = {} while true do t = {t} end",
        // integer edge cases
        "return math.mininteger % -1",
        "return math.mininteger // -1",
        "return (-9223372036854775807 - 1) % -1",
        "return (-9223372036854775807 - 1) // -1",
        "return math.mininteger % 0",
        "return math.mininteger // 0",
        "return 1 // 0",
        "return 1 % 0",
        "return 1.0 // 0",
        "return 1.0 % 0",
        "return -1 % math.mininteger",
        "return -math.mininteger",
        "return math.abs(math.mininteger)",
        "return math.fmod(math.mininteger, -1)",
        "return math.fmod(1, 0)",
        "return math.fmod(1.0, 0)",
        "return math.mininteger * -1",
        "return math.maxinteger + 1",
        "return 1 << 64",
        "return 1 << -64",
        "return 1 >> math.mininteger",
        "return 1 << math.maxinteger",
        "return ~math.mininteger",
        "return 2^63 | 0",
        "return 1.5 | 0",
        "return math.tointeger(2^63)",
        "return math.floor(2^63)",
        "return math.ceil(-2^64)",
        "return math.floor(0/0)",
        "return math.floor(-1/0)",
        "return math.huge // 1",
        "return -math.huge % 2",
        "return 0/0 == 0/0",
        "return 99999999999999999999999",
        "return 0x10000000000000000",
        "return '0x7fffffffffffffff' + 1",
        "return '1e400' // 1",
        "return '9223372036854775808' | 0",
        "return #'abc' // 0",
        // type errors
        "return nil + 1",
        "return {} .. ''",
        "return #nil",
        "return -{}",
        "return {} < {}",
        "return 1 < 'x'",
        "local t = {} t[0/0] = 1",
        "local t = {} t[nil] = 1",
        "return (nil)()",
        "return (1)()",
        "error()",
        "error(nil)",
        "error({})",
        "error(math)",
        // stdlib that must not exist
        "return pairs({})",
        "return next({})",
        "return string.rep('x', 1e12)",
        "return os.exit()",
        "return io.open('/etc/passwd')",
        "return require('os')",
        "return load('return 1')()",
        "return coroutine.yield()",
        "return setmetatable({}, {__gc = function() end})",
        "return collectgarbage()",
        "return math.random()",
        "math.randomseed(1)",
        // globals / env
        "x = 1",
        "function f() end",
        "math = nil",
        "math.sin = nil",
        "return math.sin(1)",
        "world = nil",
        // math with junk
        "return math.max()",
        "return math.min('a')",
        "return math.sin()",
        "return math.log(-1)",
        "return math.log(0, 0)",
        "return math.sqrt(-1)",
        "return math.modf(1/0)",
        "return math.ult()",
        // reflection bindings
        "return resources:get(nil)",
        "return resources:get(s('Nope'))",
        "return s(nil)",
        "return s({})",
        "local t = resources:get(s('Target')) t.health = -1",
        "local t = resources:get(s('Target')) t.health = 2^40",
        "local t = resources:get(s('Target')) t.health = 0/0",
        "local t = resources:get(s('Target')) t.health = math.mininteger",
        "local t = resources:get(s('Target')) t.small = 256",
        "local t = resources:get(s('Target')) t.speed = 'fast'",
        "local t = resources:get(s('Target')) t.speed = 1/0",
        "local t = resources:get(s('Target')) t.list[100] = 1",
        "local t = resources:get(s('Target')) return t.list[math.maxinteger]",
        "local t = resources:get(s('Target')) return t.list[-1]",
        "local t = resources:get(s('Target')) return t[math.mininteger]",
        "local t = resources:get(s('Target')) t.nope = 1",
        "local t = resources:get(s('Target')) t = t.list t.x = 1",
        "local t = resources:get(s('Target')) for i = 1, 1e9 do t.list:push(i) end",
        "local t = resources:get(s('Target')) while true do t.health = t.health + 1 end",
        "return s('Entity'):create()",
        "local e = resources:get(s('Entities')) while true do e:create() end",
        "return entities",
        "return world:nope()",
        "return resources.get()",
        "return components:get(nil)",
        // parser stress
        "return 1 +",
        "goto nowhere",
        "local",
        "return '\\xff\\xfe'",
        "return [==[ unterminated",
        "--[[ unterminated",
        "return 0x",
        "return 1e",
        "return '\\u{7FFFFFFF}'",
        "return '\\z",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    // Deep nesting must hit the parser's recursion limit, not overflow the Rust stack.
    v.push(format!("return {}1{}", "(".repeat(5000), ")".repeat(5000)));
    v.push(format!("return {}1{}", "{".repeat(5000), "}".repeat(5000)));
    v.push(format!("return {}1", "- ".repeat(5000)));
    v.push(format!("return {}", "not ".repeat(5000) + "1"));
    v.push(format!("{} end", "do ".repeat(5000)));
    v.push(format!("return 1{}", " .. 1".repeat(5000)));
    v.push(format!("return 1{}", " + 1".repeat(20000)));
    v.push(format!("local x = 1 return {}", "x ^ ".repeat(5000) + "x"));
    // Many locals / upvalues / constants.
    v.push(
        (0..300)
            .map(|i| format!("local a{i} = {i}\n"))
            .collect::<String>(),
    );
    // Register exhaustion (255 registers per function).
    let many = |n: usize, f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<Vec<_>>().join(", ");
    v.push(format!("local {} = 1", many(260, &|i| format!("a{i}"))));
    v.push(format!(
        "local {} local t = {{{}}}",
        many(200, &|i| format!("a{i}")),
        many(100, &|i| i.to_string())
    ));
    v.push(format!(
        "local f = function(...) end return f({})",
        many(300, &|i| i.to_string())
    ));
    v.push(format!(
        "local {} return math.max({})",
        many(240, &|i| format!("a{i}")),
        many(40, &|i| i.to_string())
    ));
    v.push(format!("return {}", many(300, &|i| i.to_string())));
    v.push(format!(
        "local x = {{}} return {}",
        many(300, &|_| "x".to_string())
    ));
    v.push(format!(
        "local {} = {}",
        many(240, &|i| format!("a{i}")),
        many(240, &|i| format!("{{{i}}}"))
    ));
    v.push(format!(
        "local {} return {}",
        many(250, &|i| format!("a{i}")),
        (0..60).map(|i| format!("{{a{i}, ")).collect::<String>() + &"}".repeat(60)
    ));
    v.push(format!(
        "return {{{}}}",
        (0..70000)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(",")
    ));
    v
}

fn world() -> World {
    let _ = Target::schema();
    let _ = Heartbeat::schema();
    let world = World::new();
    world.insert_resource(LuaEngine::default());
    world.insert_resource(plugins_for_session(""));
    world.insert_resource(Target {
        health: 5,
        small: 1,
        speed: 1.0,
        list: [1u32, 2, 3].into_iter().collect(),
    });
    world.insert_resource(Heartbeat::default());
    world
}

const LIMIT: Duration = Duration::from_secs(30);

/// The tests share the process-global script source slot (`plugins_for_session` consumes it):
/// run them one at a time.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn hostile_snippets_via_eval_chunk_never_panic_or_hang() {
    let _serial = serial();
    let world = world();
    for src in hostile() {
        let t0 = Instant::now();
        let out = eval_chunk(&world, &src);
        let shown: String = src.chars().take(80).collect();
        assert!(t0.elapsed() < LIMIT, "`{shown}` took {:?}", t0.elapsed());
        assert!(
            !out.contains("panicked"),
            "`{shown}` panicked inside the VM: {out}"
        );
        // The engine and world are still usable after every snippet.
        assert_eq!(eval_chunk(&world, "1 + 1"), "2", "after `{shown}`");
        assert_eq!(eval_chunk(&world, "math.sin(0)"), "0", "after `{shown}`");
    }
    assert!(eval_chunk(&world, "pairs").contains("nil"));
}

#[test]
fn hostile_snippets_as_plugin_systems_never_panic_or_hang() {
    let _serial = serial();
    let snippets = hostile();
    // One plugin per snippet (a compile error only loses that plugin) — each registers its
    // snippet as an Update system, after a heartbeat system in a plugin of its own.
    push_active_source(
        b"session:add_system_to_stage(CoreStage.Update, function()
            local h = resources:get(s('Heartbeat')) h.n = h.n + 1 end)"
            .to_vec(),
    );
    for src in &snippets {
        push_active_source(
            format!("session:add_system_to_stage(CoreStage.Update, function()\n{src}\nend)")
                .into_bytes(),
        );
    }
    // And the same snippets as plugin TOP-LEVEL code (load path).
    for src in &snippets {
        push_active_source(src.clone().into_bytes());
    }
    let mut world = world();

    let mut b = SystemStages::builder();
    install_lua_runners(&mut b);
    let mut stages = b.finish();

    for tick in 1..=2 {
        let t0 = Instant::now();
        stages.run(&mut world);
        assert!(
            t0.elapsed() < LIMIT * 4,
            "tick {tick} took {:?}",
            t0.elapsed()
        );
        assert_eq!(world.resource::<Heartbeat>().n, tick);
    }
    assert_eq!(eval_chunk(&world, "1 + 1"), "2");
}

/// The backstop: a Rust panic inside a script call (here a deliberately panicking callback put
/// into the script env) is caught and comes back as a Lua error; the engine keeps working.
#[test]
fn rust_panic_inside_script_becomes_lua_error() {
    let _serial = serial();
    let world = world();
    let engine = world.resource::<LuaEngine>().clone();
    engine.exec(|lua| {
        lua.enter(|ctx| {
            let env = ctx.singletons().get(ctx, bindings::env);
            let boom = piccolo::Callback::from_fn(&ctx, |_ctx, _fuel, _stack| {
                panic!("boom from a buggy binding");
            });
            bindings::env_entries(ctx, env)
                .set(ctx, "boom", boom)
                .unwrap();
        })
    });
    let out = eval_chunk(&world, "boom()");
    assert!(
        out.starts_with("error:") && out.contains("boom from a buggy binding"),
        "{out}"
    );
    assert_eq!(eval_chunk(&world, "1 + 1"), "2");
    let out = eval_chunk(
        &world,
        "local t = resources:get(s('Target')) t.health = 7 boom()",
    );
    assert!(out.contains("panicked"), "{out}");
    assert_eq!(
        world.resource::<Target>().health,
        7,
        "effects before the panic stand"
    );
}
