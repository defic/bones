//! Determinism of the script environment: scripts run inside the predicted, rolled-back tick on
//! every peer (native server, wasm clients), so nothing they can reach may differ by platform,
//! process or wall clock.
//! - `math` is libm-backed (bit-identical on every target) and has no `random`/`randomseed`;
//! - `^` goes through `libm::pow` (vendored piccolo patch);
//! - `pairs`/`next` are unreachable: piccolo tables hash with a per-process random `ahash` seed,
//!   so their iteration order would differ between peers;
//! - `os`/`io`/`load`/`require`/... are absent (the env is a whitelist).

use bones_ecs::prelude::*;
use bones_scripting::embedded::{eval_chunk, plugins_for_session};
use bones_scripting::lua::LuaEngine;

fn world() -> World {
    let world = World::new();
    world.insert_resource(LuaEngine::default());
    world.insert_resource(plugins_for_session(""));
    world
}

#[track_caller]
fn eval_f64(world: &World, src: &str) -> f64 {
    let out = eval_chunk(world, src);
    out.parse::<f64>()
        .unwrap_or_else(|_| panic!("`{src}` should return a number, got: {out}"))
}

#[test]
fn nondeterministic_globals_are_absent() {
    let world = world();
    for name in [
        // entropy-seeded RNG
        "math.random",
        "math.randomseed",
        // hash-order iteration
        "pairs",
        "next",
        // host access / code loading / GC introspection
        "os",
        "io",
        "require",
        "load",
        "loadstring",
        "dofile",
        "loadfile",
        "collectgarbage",
        "_G",
        "getmetatable",
        "setmetatable",
        "rawget",
        "rawset",
        "rawequal",
        "rawlen",
        "coroutine",
        "string",
        "table",
        "package",
    ] {
        assert_eq!(
            eval_chunk(&world, name),
            "nil",
            "`{name}` must not be reachable from scripts"
        );
    }
    // ... and the table is still a real math table.
    assert_eq!(eval_chunk(&world, "math.maxinteger"), i64::MAX.to_string());
}

#[test]
fn math_is_libm_bit_identical() {
    let world = world();
    let x = 1.234_567_890_123_f64;
    let cases: &[(&str, f64)] = &[
        ("math.sin(1.234567890123)", libm::sin(x)),
        ("math.cos(1.234567890123)", libm::cos(x)),
        ("math.tan(1.234567890123)", libm::tan(x)),
        ("math.asin(0.3)", libm::asin(0.3)),
        ("math.acos(0.3)", libm::acos(0.3)),
        ("math.atan(0.3)", libm::atan2(0.3, 1.0)),
        ("math.atan(0.3, -2)", libm::atan2(0.3, -2.0)),
        ("math.exp(1.234567890123)", libm::exp(x)),
        ("math.log(1.234567890123)", libm::log(x)),
        ("math.log(1.234567890123, 2)", libm::log2(x)),
        ("math.log(1.234567890123, 10)", libm::log10(x)),
        ("math.log(1.234567890123, 3)", libm::log(x) / libm::log(3.0)),
        ("math.sqrt(2)", libm::sqrt(2.0)),
        ("1.234567890123 ^ 0.5", libm::pow(x, 0.5)),
        ("2 ^ 0.1", libm::pow(2.0, 0.1)),
        ("10 ^ -3", libm::pow(10.0, -3.0)),
    ];
    for (src, want) in cases {
        let got = eval_f64(&world, src);
        assert_eq!(
            got.to_bits(),
            want.to_bits(),
            "`{src}`: got {got}, libm gives {want}"
        );
    }
}

#[test]
fn math_follows_lua_5_4() {
    let world = world();
    for (src, want) in [
        ("math.floor(3.7)", "3"),
        ("math.type(math.floor(3.7))", "integer"),
        ("math.floor(-3.5)", "-4"),
        ("math.ceil(3.2)", "4"),
        ("math.floor(2^63)", "9223372036854776000"),
        ("math.type(math.floor(2^63))", "float"),
        ("math.floor(5)", "5"),
        ("math.abs(-4)", "4"),
        ("math.abs(-4.5)", "4.5"),
        ("math.abs(math.mininteger)", &i64::MIN.to_string()),
        ("math.fmod(7, -3)", "1"),
        ("math.fmod(-7, 3)", "-1"),
        ("math.fmod(math.mininteger, -1)", "0"),
        ("math.fmod(5.5, 2)", "1.5"),
        ("math.max(1, 5, 3)", "5"),
        ("math.min(1, -5.5, 3)", "-5.5"),
        ("math.tointeger(3.0)", "3"),
        ("math.tointeger(3.5)", "nil"),
        ("math.tointeger(2^63)", "nil"),
        ("math.type(1)", "integer"),
        ("math.type(1.0)", "float"),
        ("math.type('1')", "nil"),
        ("math.ult(1, -1)", "true"),
        ("math.modf(3.7)", "3, 0.7000000000000002"),
        ("math.modf(-3.7)", "-3, -0.7000000000000002"),
        ("math.huge", "inf"),
        ("math.pi", &std::f64::consts::PI.to_string()),
    ] {
        assert_eq!(eval_chunk(&world, src), want, "`{src}`");
    }
    for (src, needle) in [
        ("math.fmod(1, 0)", "zero"),
        ("math.max()", "number expected"),
        ("math.sin('x')", "error"),
        ("math.min(1, {})", "number expected"),
    ] {
        let out = eval_chunk(&world, src);
        assert!(
            out.starts_with("error:") && out.contains(needle),
            "`{src}`: {out}"
        );
    }
}

/// Phase 0 found `math.mininteger % -1` panicking inside piccolo (constant folding and the VM
/// share `Constant::modulo`). Integer edge cases are now Lua 5.4 results, never panics.
#[test]
fn integer_edge_cases_do_not_panic() {
    let world = world();
    let min = i64::MIN.to_string();
    for (src, want) in [
        ("math.mininteger % -1", "0"),
        ("(-9223372036854775807 - 1) % -1", "0"),
        ("math.mininteger // -1", min.as_str()),
        ("(-9223372036854775807 - 1) // -1", min.as_str()),
        ("-1 % math.mininteger", "-1"),
        ("-7 % 3", "2"),
        ("-7 // 2", "-4"),
        ("math.mininteger * -1", min.as_str()),
        ("-math.mininteger", min.as_str()),
        ("math.maxinteger + 1", min.as_str()),
        ("1 << 64", "0"),
        ("1 << 63", min.as_str()),
        ("1 >> -1", "2"),
        ("1 >> math.mininteger", "0"),
        ("1 << math.mininteger", "0"),
    ] {
        assert_eq!(eval_chunk(&world, src), want, "`{src}`");
    }
    // Division by zero is an error, not a panic.
    for src in [
        "1 // 0",
        "1 % 0",
        "math.mininteger % 0",
        "math.mininteger // 0",
    ] {
        assert!(eval_chunk(&world, src).starts_with("error:"), "`{src}`");
    }
    // Integer `for` loops at the integer limits run the right number of times and terminate.
    assert_eq!(
        eval_chunk(
            &world,
            "local n = 0 for i = math.maxinteger - 2, math.maxinteger do n = n + 1 end return n"
        ),
        "3"
    );
    assert_eq!(
        eval_chunk(&world, "local n = 0 for i = math.mininteger + 2, math.mininteger, -1 do n = n + 1 end return n"),
        "3"
    );
    let out = eval_chunk(&world, "for i = 1, 10, 0 do end");
    assert!(out.contains("step is zero"), "{out}");
}

/// `pairs`/`next` are gone, so table iteration order is unobservable; `#` is a border search
/// on presence, not on hash layout, and stays deterministic.
#[test]
fn table_length_is_layout_independent() {
    let world = world();
    let src = "local t = {} for i = 1, 100 do t[i] = i end t[50] = nil t[200] = 1 return #t";
    let first = eval_chunk(&world, src);
    for _ in 0..5 {
        // Fresh engines: a fresh ahash seed per table, same answer.
        assert_eq!(eval_chunk(&self::world(), src), first);
    }
    let out = eval_chunk(&world, "for k, v in pairs({1, 2}) do end");
    assert!(out.starts_with("error:"), "{out}");
}

/// The VM — and so the env and its tables — is shared by every rollback clone and never
/// snapshotted: if a script could overwrite an env entry (`math = nil`, `math.sin = f`), the
/// change would survive rollback and differ for a peer that joined later with a fresh VM. The env
/// and its tables are read-only proxies (assignments to EXISTING keys bypass a plain
/// `__newindex`, so a whitelist table alone was not enough).
#[test]
fn env_entries_are_read_only() {
    let world = world();
    for src in [
        "math = nil",
        "math.sin = nil",
        "math.random = function() return 4 end",
        "CoreStage.Update = nil",
        "print = nil",
        "s = nil",
        "resources = nil",
        "world = nil",
        "brand_new_global = 1",
    ] {
        let out = eval_chunk(&world, src);
        assert!(
            out.starts_with("error:"),
            "`{src}` must be refused, got: {out}"
        );
    }
    assert_eq!(eval_chunk(&world, "math.sin(0)"), "0");
    assert_eq!(eval_chunk(&world, "math.random"), "nil");
    assert_eq!(eval_chunk(&world, "CoreStage.Update ~= nil"), "true");
    assert_eq!(eval_chunk(&world, "brand_new_global"), "nil");
    // Locals still work, of course.
    assert_eq!(eval_chunk(&world, "local math = 5 return math"), "5");
}
