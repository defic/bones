//! Runaway scripts: every script execution (console chunk, system closure, plugin load) runs on a
//! fuel budget. `while true do end` becomes a Lua error instead of hanging the tick, and it errors
//! at the SAME instruction on every peer (fuel is counted per VM instruction, never by time), so
//! the partial effects left behind are identical everywhere.

use std::time::{Duration, Instant};

use bones_ecs::prelude::*;
use bones_scripting::embedded::{eval_chunk, plugins_for_session};
use bones_scripting::lua::{LuaEngine, DEFAULT_FUEL_BUDGET};

#[derive(HasSchema, Clone, Default, Debug)]
#[repr(C)]
struct Count {
    n: i64,
}

fn world() -> World {
    let _ = Count::schema();
    let world = World::new();
    world.insert_resource(LuaEngine::default());
    world.insert_resource(plugins_for_session(""));
    world.insert_resource(Count::default());
    world
}

#[test]
fn infinite_loops_error_instead_of_hanging() {
    let world = world();
    for src in [
        "while true do end",
        "repeat until false",
        "for i = 1, math.huge do end",
        "::top:: goto top",
        "local function f() return f() end return f()",
        "local function f() return 1 + f() end return f()",
        "local s = 'x' while true do s = s .. 'x' end",
        "local t, i = {}, 0 while true do i = i + 1 t[i] = i end",
    ] {
        let t0 = Instant::now();
        let out = eval_chunk(&world, src);
        assert!(out.starts_with("error:"), "`{src}` must error, got: {out}");
        assert!(
            out.contains("instruction budget"),
            "`{src}` should hit the fuel budget: {out}"
        );
        assert!(
            t0.elapsed() < Duration::from_secs(20),
            "`{src}` took {:?}",
            t0.elapsed()
        );
    }
    // The engine is still healthy afterwards.
    assert_eq!(eval_chunk(&world, "1 + 1"), "2");
}

/// The budget error lands at the same instruction every time, on every engine: two independent
/// "peers" (separate worlds, separate VMs) count exactly the same number of iterations.
#[test]
fn budget_error_point_is_deterministic() {
    let src = "local c = resources:get(s('Count')) while true do c.n = c.n + 1 end";
    let mut counts = Vec::new();
    for _ in 0..3 {
        let world = world();
        assert!(eval_chunk(&world, src).contains("instruction budget"));
        counts.push(world.resource::<Count>().n);
        // A second run on the same engine (GC state, caches warm) stops at the same place.
        assert!(eval_chunk(&world, src).contains("instruction budget"));
        assert_eq!(world.resource::<Count>().n, 2 * counts[0]);
    }
    assert!(
        counts[0] > 1000,
        "the loop made progress before the budget hit: {}",
        counts[0]
    );
    assert!(counts.iter().all(|&n| n == counts[0]), "{counts:?}");
}

#[test]
fn budget_is_configurable() {
    let world = world();
    let engine = world.resource::<LuaEngine>().clone();
    assert_eq!(engine.fuel_budget(), DEFAULT_FUEL_BUDGET);

    let loop_100k = "local n = 0 for i = 1, 100000 do n = n + 1 end return n";
    assert_eq!(eval_chunk(&world, loop_100k), "100000");

    engine.set_fuel_budget(20_000);
    assert_eq!(engine.fuel_budget(), 20_000);
    assert!(eval_chunk(&world, loop_100k).contains("instruction budget"));
    // Small scripts still run under a small budget.
    assert_eq!(
        eval_chunk(
            &world,
            "local n = 0 for i = 1, 100 do n = n + 1 end return n"
        ),
        "100"
    );

    // The iteration count at the error point scales with the budget.
    let src = "local c = resources:get(s('Count')) while true do c.n = c.n + 1 end";
    eval_chunk(&world, src);
    let small = world.resource::<Count>().n;
    world.resource_mut::<Count>().n = 0;
    engine.set_fuel_budget(200_000);
    eval_chunk(&world, src);
    let large = world.resource::<Count>().n;
    assert!(
        large > 5 * small,
        "small budget {small} iterations, large {large}"
    );

    engine.set_fuel_budget(DEFAULT_FUEL_BUDGET);
    assert_eq!(eval_chunk(&world, loop_100k), "100000");
}
