//! Script PLUGINS under the fuel budget: a plugin whose top-level chunk never returns, and a
//! system that loops forever every tick, both become logged Lua errors — `stages.run` returns,
//! and the healthy systems (and plugins) keep running every tick. Own test binary: the embedded
//! source slot is process-global.

use std::time::{Duration, Instant};

use bones_ecs::prelude::*;
use bones_scripting::embedded::{
    install_lua_runners, install_resolve_lua_runner, plugins_for_session, push_active_source,
};
use bones_scripting::lua::LuaEngine;

#[derive(HasSchema, Clone, Default, Debug)]
#[repr(C)]
struct Ticks {
    healthy: u32,
    other_plugin: u32,
    resolves: u32,
}

const HUNG_LOAD: &str = "while true do end";

const PLUGIN: &str = r#"
session:add_system_to_stage(CoreStage.Update, function()
    local t = resources:get(s("Ticks"))
    t.healthy = t.healthy + 1
end)
session:add_system_to_stage(CoreStage.Update, function()
    while true do end
end)
session:add_system_to_stage(CoreStage.PostUpdate, function()
    local x = 0
    for i = 1, math.maxinteger do x = x + i end
end)
session:add_resolve_system(function()
    local t = resources:get(s("Ticks"))
    t.resolves = t.resolves + 1
    repeat until false
end)
"#;

const OTHER: &str = r#"
session:add_system_to_stage(CoreStage.Last, function()
    local t = resources:get(s("Ticks"))
    t.other_plugin = t.other_plugin + 1
end)
"#;

#[test]
fn runaway_plugins_and_systems_do_not_hang_the_tick() {
    let _ = Ticks::schema();
    push_active_source(HUNG_LOAD.as_bytes().to_vec());
    push_active_source(PLUGIN.as_bytes().to_vec());
    assert!(push_active_source(OTHER.as_bytes().to_vec()));
    let mut world = World::new();
    world.insert_resource(LuaEngine::default());
    world.insert_resource(plugins_for_session(""));
    world.insert_resource(Ticks::default());

    let mut b = SystemStages::builder();
    install_lua_runners(&mut b);
    let mut stages = b.finish();
    let mut rb = SystemStages::builder();
    install_resolve_lua_runner(&mut rb);
    let mut resolve = rb.finish();

    let t0 = Instant::now();
    for _ in 0..3 {
        stages.run(&mut world);
        resolve.run(&mut world);
    }
    assert!(
        t0.elapsed() < Duration::from_secs(60),
        "3 ticks took {:?}",
        t0.elapsed()
    );

    let t = world.resource::<Ticks>().clone();
    assert_eq!(t.healthy, 3, "the healthy system ran every tick");
    assert_eq!(
        t.other_plugin, 3,
        "plugins after the hung one still load and run"
    );
    assert_eq!(
        t.resolves, 3,
        "the runaway resolve hook's effects before the budget stand"
    );
}
