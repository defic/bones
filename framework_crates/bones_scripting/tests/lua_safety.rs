//! Negative tests: nothing a Lua script (a mod, or a REPLICATED console line that runs on every
//! peer in the same tick) does through the reflection bindings may panic the sim. Each bad write
//! must come back as a Lua error, leave the World valid (values untouched, enums whole, clones
//! and drops sound), and the next chunk must run normally.

use bones_ecs::prelude::*;
use bones_scripting::embedded::{
    eval_chunk, install_eval_runner, plugins_for_session, EvalQueue, EvalResults,
};
use bones_scripting::lua::LuaEngine;

#[derive(HasSchema, Clone, Default, Debug, PartialEq)]
#[repr(C)]
struct Item {
    x: i32,
}

#[derive(HasSchema, Clone, Default, Debug, PartialEq)]
#[repr(C)]
struct V2 {
    x: f32,
    y: f32,
}

/// Opaque to reflection: Lua sees it as a primitive it cannot write.
#[derive(HasSchema, Clone, Default, Debug, PartialEq)]
#[schema(opaque)]
struct Opaq(u64);

/// A payload type with no `Default` — the `Locked` variant can't be built reflectively.
#[derive(HasSchema, Clone, Debug, PartialEq)]
#[schema(no_default)]
#[repr(C)]
struct NoDef {
    v: u32,
}

#[derive(HasSchema, Clone, Debug, PartialEq)]
#[repr(C, u8)]
#[allow(dead_code)] // `Locked` is only ever targeted (and refused) via reflection
enum Mode {
    Idle { n: u32, tags: SVec<u32> },
    Locked { nd: NoDef },
}
impl Default for Mode {
    fn default() -> Self {
        Mode::Idle { n: 0, tags: SVec::default() }
    }
}

#[derive(HasSchema, Clone, Default, Debug, PartialEq)]
#[repr(C)]
struct Probe {
    small: u8,
    health: u32,
    signed: i8,
    list: SVec<Item>,
    op: Opaq,
    mode: Mode,
    pos: V2,
    vel: V2,
}

fn probe() -> Probe {
    Probe {
        small: 1,
        health: 5,
        signed: -3,
        list: [Item { x: 10 }].into_iter().collect(),
        op: Opaq(77),
        mode: Mode::Idle { n: 9, tags: [1u32, 2, 3].into_iter().collect() },
        pos: V2 { x: 1.0, y: 2.0 },
        vel: V2 { x: 3.0, y: 4.0 },
    }
}

/// Alias every chunk starts with (what a game's `EvalPrelude` would do).
const P: &str = "local probe = resources:get(s(\"Probe\")) ";

fn world() -> World {
    for s in [Probe::schema(), NoDef::schema(), Item::schema(), Entity::schema(), Entities::schema()] {
        let _ = s; // registers the schema for `s("…")` lookups
    }
    let world = World::new();
    world.insert_resource(LuaEngine::default());
    world.insert_resource(EvalQueue::default());
    world.insert_resource(EvalResults::default());
    // Also installs the Lua type data (Entities metatable) once per process.
    world.insert_resource(plugins_for_session(""));
    world.insert_resource(probe());
    world
}

fn eval(world: &World, src: &str) -> String {
    eval_chunk(world, &format!("{P}{src}"))
}

#[track_caller]
fn assert_err(world: &World, src: &str, needle: &str) {
    let out = eval(world, src);
    assert!(out.starts_with("error:"), "`{src}` must be a Lua error, got: {out}");
    assert!(out.contains(needle), "`{src}` error should mention `{needle}`: {out}");
}

/// The World is fine: the probe is exactly what it was, cloning it (every clone_fn) and dropping
/// the clone (every drop_fn) is sound, and a following chunk executes normally.
#[track_caller]
fn assert_world_ok(world: &World, expect: &Probe) {
    // (Debug, not PartialEq: `SVec`'s `==` needs schema eq_fns these test types don't declare.)
    assert_eq!(format!("{:?}", &*world.resource::<Probe>()), format!("{expect:?}"));
    drop(world.clone());
    assert_eq!(eval(world, "return probe.health"), expect.health.to_string());
}

#[test]
fn out_of_range_integer_writes_are_lua_errors() {
    let w = world();
    assert_err(&w, "probe.health = -1", "out of range for u32");
    assert_err(&w, "probe.health = probe.health - 6", "out of range for u32");
    assert_err(&w, "probe.small = 300", "out of range for u8");
    assert_err(&w, "probe.small = -1", "out of range for u8");
    assert_err(&w, "probe.signed = 128", "out of range for i8");
    assert_err(&w, "probe.list[0].x = 2147483648", "out of range for i32");
    assert_world_ok(&w, &probe());

    // In-range writes still land.
    assert_eq!(eval(&w, "probe.small = 255 probe.signed = -128"), "ok");
    assert_eq!((w.resource::<Probe>().small, w.resource::<Probe>().signed), (255, -128));
}

#[test]
fn vec_index_past_len_and_name_on_vec_are_lua_errors() {
    let w = world();
    // Read past len, write past len (the fork's mutable vec path used to panic), write through
    // a past-len element, and a NAME on a vec (also used to panic).
    assert_err(&w, "return probe.list[1].x", "Field not found");
    assert_err(&w, "probe.list[5] = probe.list[0]", "Field not found");
    assert_err(&w, "probe.list[1].x = 3", "Field not found");
    assert_err(&w, "probe.list.foo = 3", "Field not found");
    // Out-of-range numeric index on a STRUCT (upstream unwrap) — read and write.
    assert_err(&w, "return probe[42]", "Field not found");
    assert_err(&w, "probe[42] = 1", "Field not found");
    assert_world_ok(&w, &probe());

    // The sugar still works: push grows, len reads, index writes.
    assert_eq!(eval(&w, "local it = probe.list:push() it.x = 4 return probe.list.len"), "2");
    assert_eq!(w.resource::<Probe>().list[1].x, 4);
}

#[test]
fn opaque_assignment_is_a_lua_error() {
    let w = world();
    assert_err(&w, "probe.op = 5", "not writable from Lua");
    assert_err(&w, "probe.op = probe.op", "not writable from Lua");
    assert_err(&w, "probe.pos = 5", "expected a reflected value");
    assert_world_ok(&w, &probe());
}

#[test]
fn variant_switch_to_non_default_variant_is_a_lua_error_and_enum_stays_whole() {
    let w = world();
    assert_err(&w, "probe.mode:variant(\"Locked\")", "has no Default");
    assert_err(&w, "probe.mode:variant(\"Nope\")", "no variant named");
    // Still the old variant, payload (incl. the heap-backed SVec) intact — the old code had
    // already dropped it and written the new tag before panicking.
    assert_eq!(eval(&w, "return probe.mode:variant()"), "Idle");
    assert_eq!(eval(&w, "return probe.mode.n"), "9");
    assert_world_ok(&w, &probe());
}

#[test]
fn self_aliasing_struct_assignment_works_instead_of_panicking() {
    let w = world();
    // Reads and writes the SAME resource cell — used to be a borrow-conflict panic.
    assert_eq!(eval(&w, "probe.pos = probe.vel"), "ok");
    assert_eq!(w.resource::<Probe>().pos, V2 { x: 3.0, y: 4.0 });
}

#[test]
fn forged_entities_and_non_default_schemas_are_lua_errors() {
    let w = world();
    // `Entity::default()` is INVALID (index u32::MAX): any store lookup with it would index
    // out of bounds.
    assert_err(&w, "return components:get(s(\"Entity\"):create(), s(\"Probe\"))", "invalid entity");
    assert_err(
        &w,
        "components:insert(s(\"Entity\"):create(), s(\"Item\"):create())",
        "invalid entity",
    );
    assert_err(&w, "resources:get(s(\"Entities\")):kill(s(\"Entity\"):create())", "invalid entity");
    assert_err(&w, "return s(\"NoDef\"):create()", "has no Default");
    // Calling the entities method on the wrong ref is a type error, not a cast panic.
    assert_err(&w, "local ents = resources:get(s(\"Entities\")) ents.create(probe)", "error");
    assert_world_ok(&w, &probe());

    // Real entities still work end to end.
    assert_eq!(
        eval(
            &w,
            "local ents = resources:get(s(\"Entities\")) local e = ents:create() \
             local it = s(\"Item\"):create() it.x = 12 components:insert(e, it) \
             return components:get(e, s(\"Item\")).x"
        ),
        "12"
    );
}

/// The replicated console path: a queued chunk with a bad line in the middle errors (partial
/// effects before the bad line stand, identically on every peer), the runner never panics, and
/// the next queued chunk runs.
#[test]
fn replicated_eval_chunk_with_bad_line_errors_without_panicking() {
    let w = world();
    let mut b = SystemStages::builder();
    install_eval_runner(&mut b);
    let mut stages = b.finish();
    let mut w = w;

    w.resource_mut::<EvalQueue>().0.extend([
        format!("{P}probe.health = 7\nprobe.small = 999\nprobe.health = 8"),
        format!("{P}probe.list[3].x = 1"),
        format!("{P}probe.mode:variant(\"Locked\")"),
        format!("{P}probe.op = 1"),
        format!("{P}probe.health = probe.health + 1"),
    ]);
    stages.run(&mut w);
    let results = w.resource::<EvalResults>().0.clone();
    assert_eq!(results.len(), 5, "{results:?}");
    for (i, r) in results.iter().take(4).enumerate() {
        assert!(r.starts_with("error:"), "chunk {i}: {r}");
    }
    assert_eq!(results[4], "ok");

    let mut expect = probe();
    expect.health = 8; // 7 from the first chunk's good line, +1 from the last chunk
    assert_world_ok(&w, &expect);

    // And the stages keep running on later ticks.
    w.resource_mut::<EvalQueue>().0.push(format!("{P}probe.health = 1"));
    stages.run(&mut w);
    assert_eq!(w.resource::<Probe>().health, 1);
}
