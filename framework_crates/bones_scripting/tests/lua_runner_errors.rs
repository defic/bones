//! Script PLUGINS (the per-stage runners + the confirmed-phase resolve runner): a system that
//! errors every tick (out-of-range write) or calls `session:add_*` while its runner is iterating
//! the plugin's systems is a logged Lua error — the other systems keep running every tick and
//! the sim never panics. Own test binary: the embedded source slot is process-global.

use bones_ecs::prelude::*;
use bones_scripting::embedded::{
    install_lua_runners, install_resolve_lua_runner, plugins_for_session, set_active_source,
};
use bones_scripting::lua::LuaEngine;

#[derive(HasSchema, Clone, Default, Debug)]
#[repr(C)]
struct Counter {
    ticks: u32,
    small: u8,
    resolves: u32,
}

const SCRIPT: &str = r#"
session:add_system_to_stage(CoreStage.Update, function()
    local c = resources:get(s("Counter"))
    c.ticks = c.ticks + 1
end)
-- u8 overflow on the 3rd tick: errors every tick from then on.
session:add_system_to_stage(CoreStage.Update, function()
    local c = resources:get(s("Counter"))
    c.small = c.small + 100
end)
-- Registering systems from INSIDE a running system: the runner holds the plugin's systems.
session:add_system_to_stage(CoreStage.Update, function()
    session:add_system_to_stage(CoreStage.Update, function() end)
end)
session:add_resolve_system(function()
    local c = resources:get(s("Counter"))
    c.resolves = c.resolves + 1
    session:add_resolve_system(function() end)
end)
"#;

#[test]
fn erroring_plugin_systems_never_panic_and_others_keep_running() {
    let _ = Counter::schema();
    assert!(set_active_source(SCRIPT.as_bytes().to_vec()));
    let mut world = World::new();
    world.insert_resource(LuaEngine::default());
    world.insert_resource(plugins_for_session(""));
    world.insert_resource(Counter::default());

    let mut b = SystemStages::builder();
    install_lua_runners(&mut b);
    let mut stages = b.finish();
    let mut rb = SystemStages::builder();
    install_resolve_lua_runner(&mut rb);
    let mut resolve = rb.finish();

    for _ in 0..5 {
        stages.run(&mut world);
        resolve.run(&mut world);
    }
    let c = world.resource::<Counter>().clone();
    assert_eq!(c.ticks, 5, "the healthy system ran every tick");
    assert_eq!(c.small, 200, "the overflowing write errored and left the value untouched");
    assert_eq!(c.resolves, 5, "the resolve hook ran every batch (its add_* errored after)");
}
