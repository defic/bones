use crate::prelude::*;
use gc_arena_derive::Collect;
use piccolo::{
    self as lua, meta_ops, meta_ops::MetaResult, BoxSequence, Callback, CallbackReturn, Context,
    Error, Sequence, SequencePoll, Stack,
};

use super::*;

#[cfg(not(target_os = "emscripten"))]
pub mod assets;
pub mod components;
pub mod entities;
pub mod resources;
pub mod schema;
pub mod world;

pub mod ecsref;
pub use ecsref::*;

/// Registers lua binding typedatas for bones_framework types.
pub fn register_lua_typedata() {
    Entities::schema()
        .type_data
        .insert(SchemaLuaEcsRefMetatable(entities::entities_metatable))
        .unwrap();
}

/// Read an [`Entity`] argument from a Lua ref, rejecting forged/invalid ones (e.g.
/// `s("Entity"):create()` is `Entity::INVALID`, and an entity's index field is writable) whose
/// index lies outside the keyspace — any per-entity storage lookup with it would index out of
/// bounds and panic.
pub(crate) fn entity_arg(r: &EcsRef) -> Result<Entity, anyhow::Error> {
    let b = r.try_borrow()?;
    let e = *b.schema_ref()?.try_cast::<Entity>()?;
    if e.index() as usize >= Entities::capacity() {
        anyhow::bail!("invalid entity {e:?}");
    }
    Ok(e)
}

/// [`WorldRef::try_with`] with the access error turned into a Lua-facing error (a world ref
/// used outside the runner's scope, or while the world is borrowed).
pub(crate) fn with_world<R>(
    world: &WorldRef,
    f: impl FnOnce(&World) -> Result<R, anyhow::Error>,
) -> Result<R, anyhow::Error> {
    world
        .try_with(|w| f(w))
        .map_err(|e| anyhow::format_err!("world not accessible here: {e:?}"))?
}

pub fn no_newindex(ctx: Context) -> Callback {
    Callback::from_fn(&ctx, |_ctx, _fuel, _stack| {
        Err(anyhow::format_err!("Creating fields not allowed on this type").into())
    })
}

/// Generate the environment table for executing scripts under.
/// Wrap `table` in an empty proxy whose `__index` is `table` and whose `__newindex` errors, so
/// Lua can read it but never change it.
///
/// Why: the Lua VM (and every table in it) lives OUTSIDE the rollback snapshot and is shared by
/// all clones of a session. If a script (or a replicated console line) could do `math = nil` or
/// `math.sin = f`, that change would persist across rollback and differ for a peer that joins
/// later with a fresh VM — a silent desync. A plain table with only `__newindex` is not enough:
/// assignments to EXISTING keys never consult `__newindex`.
pub fn read_only<'gc>(ctx: Context<'gc>, table: Table<'gc>, error: &'static str) -> Table<'gc> {
    let proxy = Table::new(&ctx);
    let metatable = Table::new(&ctx);
    metatable.set(ctx, "__index", table).unwrap();
    metatable
        .set(
            ctx,
            "__newindex",
            Callback::from_fn(&ctx, move |_ctx, _fuel, _stack| {
                Err(anyhow::format_err!("{error}").into())
            }),
        )
        .unwrap();
    proxy.set_metatable(&ctx, Some(metatable));
    proxy
}

/// The table behind a [`read_only`] proxy (the script env's entries live there); any other
/// table is returned as is. Rust code that installs env entries (the per-run `world`
/// userdata, a plugin's `session`) writes through this.
pub fn env_entries<'gc>(ctx: Context<'gc>, env: Table<'gc>) -> Table<'gc> {
    if let Some(mt) = env.metatable() {
        if let Value::Table(entries) = mt.get(ctx, "__index") {
            return entries;
        }
    }
    env
}

/// Generate the environment table for executing scripts under: a [`read_only`] proxy over a
/// whitelist of entries (no access to the Lua globals).
pub fn env(ctx: Context) -> Table {
    let env = Table::new(&ctx);

    // Deterministic math (libm-backed, no `random`) — see `lua/math.rs`. The env is a WHITELIST:
    // it has no `__index` to the globals, so nothing else from the stdlib is reachable. In
    // particular `pairs`/`next` stay unavailable on purpose: piccolo tables hash with a
    // per-process random `ahash` seed (and by pointer for table/function keys), so iteration
    // order differs between peers. Do not add them without a deterministic replacement.
    let math = super::math_table(ctx);
    env.set(ctx, "math", read_only(ctx, math, "`math` is read-only")).unwrap();

    let schema_fn = ctx.singletons().get(ctx, schema::schema_fn);
    env.set(ctx, "schema", schema_fn).unwrap();
    env.set(ctx, "s", schema_fn).unwrap(); // Alias for schema
    let schema_of_fn = ctx.singletons().get(ctx, schema::schema_of_fn);
    env.set(ctx, "schema_of", schema_of_fn).unwrap();

    WorldRef::default().add_to_env(ctx, env);

    // Set the `CoreStage` enum global
    let core_stage_table = Table::new(&ctx);
    for (name, stage) in [
        ("First", CoreStage::First),
        ("PreUpdate", CoreStage::PreUpdate),
        ("Update", CoreStage::Update),
        ("PostUpdate", CoreStage::PostUpdate),
        ("Last", CoreStage::Last),
    ] {
        core_stage_table
            .set(ctx, name, UserData::new_static(&ctx, stage))
            .unwrap();
    }
    env.set(ctx, "CoreStage", read_only(ctx, core_stage_table, "`CoreStage` is read-only"))
        .unwrap();

    macro_rules! add_log_fn {
        ($level:ident) => {
            let $level = Callback::from_fn(&ctx, |ctx, _fuel, mut stack| {
                #[derive(Debug, Copy, Clone, Eq, PartialEq, Collect)]
                #[collect(require_static)]
                enum Mode {
                    Init,
                    First,
                }

                #[derive(Collect)]
                #[collect(no_drop)]
                struct PrintSeq<'gc> {
                    mode: Mode,
                    values: Vec<Value<'gc>>,
                }

                impl<'gc> Sequence<'gc> for PrintSeq<'gc> {
                    fn poll<'a>(
                        &mut self,
                        ctx: Context<'gc>,
                        _ex: piccolo::Execution<'gc, '_>,
                        mut stack: Stack<'gc, 'a>,
                    ) -> Result<SequencePoll<'gc>, Error<'gc>> {
                        if self.mode == Mode::Init {
                            self.mode = Mode::First;
                        } else {
                            self.values.push(stack.get(0));
                        }
                        stack.clear();

                        while let Some(value) = self.values.pop() {
                            match meta_ops::tostring(ctx, value)? {
                                MetaResult::Value(v) => tracing::$level!("{v}"),
                                MetaResult::Call(call) => {
                                    stack.extend(call.args);
                                    return Ok(SequencePoll::Call {
                                        function: call.function,
                                        is_tail: false,
                                    });
                                }
                            }
                        }

                        Ok(SequencePoll::Return)
                    }
                }

                Ok(CallbackReturn::Sequence(BoxSequence::new(
                    &ctx,
                    PrintSeq {
                        mode: Mode::Init,
                        values: stack.drain(..).rev().collect(),
                    },
                )))
            });
            env.set(ctx, stringify!($level), $level).unwrap();
        };
    }

    // Register logging callbacks
    add_log_fn!(trace);
    add_log_fn!(debug);
    add_log_fn!(info);
    add_log_fn!(warn);
    add_log_fn!(error);
    env.set(ctx, "print", info).unwrap();

    // Scripts can neither create globals nor overwrite these entries (see `read_only`).
    read_only(
        ctx,
        env,
        "Cannot set global variables, you must use `world` to persist any state across frames.",
    )
}
