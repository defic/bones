use crate::prelude::*;

#[cfg(not(target_arch = "wasm32"))]
use bevy_tasks::{ComputeTaskPool, TaskPool, ThreadExecutor};
#[cfg(not(target_os = "emscripten"))]
use bones_asset::dashmap::mapref::one::{MappedRef, MappedRefMut};
#[cfg(not(target_os = "emscripten"))]
use bones_lib::ecs::utils::*;

use parking_lot::Mutex;
pub use piccolo;

/// The executor handle the lua machinery hands around. Native: the engine's dedicated
/// `bevy_tasks::ThreadExecutor`. wasm: a unit dummy — the build is single-threaded and pulling
/// `bevy_tasks` in at all links its wasm-bindgen shims, whose `__wbindgen_placeholder__` imports
/// are unresolvable on emscripten (the module then hangs at dlopen; found 2026-07-22).
#[cfg(not(target_arch = "wasm32"))]
pub type ScriptExecutor = Arc<ThreadExecutor<'static>>;
/// See the native alias above.
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Default)]
pub struct ScriptExecutor;
use piccolo::{
    compiler::{LineNumber, ParseError},
    registry::{Fetchable, Stashable},
    Closure, Context, Executor, FromMultiValue, FromValue, Fuel, Lua, PrototypeError,
    StashedClosure, StashedExecutor, Table, UserData, Value,
};
use send_wrapper::SendWrapper;
use std::{any::Any, cell::Cell, rc::Rc, sync::Arc};

#[macro_use]
pub mod freeze;
pub use freeze::*;

mod asset;
pub use asset::*;

mod ext;
pub use ext::*;

mod math;
pub use math::math_table;

pub mod bindings;

/// Install the lua scripting plugin.
#[cfg(not(target_os = "emscripten"))]
pub fn lua_game_plugin(game: &mut Game) {
    // Register asset type.
    LuaScript::register_schema();

    // Add `SchemaLuaMetatable` type data for common types.
    bindings::register_lua_typedata();

    // Initialize the lua engine resource.
    game.init_shared_resource::<LuaEngine>();
}

/// A [`SessionPlugin] that will run the provided lua plugins
#[cfg(not(target_os = "emscripten"))]
pub struct LuaPluginLoaderSessionPlugin(pub Arc<Vec<Handle<LuaPlugin>>>);

/// Resource containing the lua plugins that have been installed in this session.
///
/// Excluded from [`World`] serialization via [`SkipSerialize`]: this is local runtime state
/// (loaded-script handles) that every machine sets up itself, not simulation state.
#[cfg(not(target_os = "emscripten"))]
#[derive(HasSchema, Deref, DerefMut, Default, Clone)]
#[type_data(SkipSerialize)]
pub struct LuaPlugins(pub Arc<Vec<Handle<LuaPlugin>>>);

#[cfg(not(target_os = "emscripten"))]
impl SessionPlugin for LuaPluginLoaderSessionPlugin {
    fn install(self, session: &mut SessionBuilder) {
        session.insert_resource(LuaPlugins(self.0));

        for lua_stage in [
            CoreStage::First,
            CoreStage::PreUpdate,
            CoreStage::Update,
            CoreStage::PostUpdate,
            CoreStage::Last,
        ] {
            session.stages.add_system_to_stage(
                lua_stage,
                move |engine: Res<LuaEngine>,
                      asset_server: Res<AssetServer>,
                      lua_plugins: Res<LuaPlugins>,
                      world: &World| {
                    engine.exec(|lua| {
                        Frozen::<Freeze![&'freeze World]>::in_scope(world, |world| {
                            lua.enter(|ctx| {
                                let env = ctx.singletons().get(ctx, bindings::env);
                                let worldref = WorldRef(world);
                                worldref.add_to_env(ctx, env);
                            });

                            for plugin_handle in lua_plugins.iter() {
                                let Some(plugin) = asset_server.try_get(*plugin_handle) else {
                                    return;
                                };
                                let plugin = plugin.unwrap();

                                // Load the plugin if necessary
                                if !plugin.has_loaded() {
                                    if let Err(e) = plugin.load(engine.executor.clone(), lua) {
                                        tracing::error!("Error loading lua plugin: {e}");
                                    }
                                }

                                let mut systems = plugin.systems.borrow_mut();
                                let systems = systems.as_loaded_mut();

                                for (has_run, closure) in &mut systems.startup {
                                    if !*has_run {
                                        let executor = lua.enter(|ctx| {
                                            let closure = ctx.registry().fetch(closure);
                                            let ex = Executor::start(ctx, closure.into(), ());
                                            ctx.registry().stash(&ctx, ex)
                                        });
                                        if let Err(e) = execute_budgeted::<()>(lua, &executor) {
                                            tracing::error!("Error running lua plugin system: {e}");
                                        }

                                        *has_run = true;
                                    }
                                }

                                for (stage, closure) in &systems.core_stages {
                                    if stage == &lua_stage {
                                        let executor = lua.enter(|ctx| {
                                            let closure = ctx.registry().fetch(closure);
                                            let ex = Executor::start(ctx, closure.into(), ());
                                            ctx.registry().stash(&ctx, ex)
                                        });
                                        if let Err(e) = execute_budgeted::<()>(lua, &executor) {
                                            tracing::error!("Error running lua plugin system: {e}");
                                        }
                                    }
                                }
                            }
                        })
                    });
                },
            );
        }
    }
}

/// A frozen reference to the ECS [`World`].
///
// This type can be converted into lua userdata for accessing the world from lua.
#[derive(Deref, DerefMut, Clone)]
pub struct WorldRef(pub Frozen<Freeze![&'freeze World]>);
impl Default for WorldRef {
    fn default() -> Self {
        Self(Frozen::new())
    }
}
impl<'gc> FromValue<'gc> for &'gc WorldRef {
    fn from_value(_ctx: Context<'gc>, value: Value<'gc>) -> Result<Self, piccolo::TypeError> {
        value.as_static_user_data::<WorldRef>()
    }
}

impl WorldRef {
    /// Convert this [`WorldRef`] into a Lua userdata.
    pub fn into_userdata(self, ctx: Context<'_>) -> UserData<'_> {
        let data = UserData::new_static(&ctx, self);
        data.set_metatable(
            &ctx,
            Some(ctx.singletons().get(ctx, bindings::world::metatable)),
        );
        data
    }

    /// Add this world to the lua environment (globals + env userdata for world/components/
    /// resources/assets) — public so external stage runners can replicate the session plugin.
    pub fn add_to_env<'gc>(&self, ctx: Context<'gc>, env: Table<'gc>) {
        ctx.globals()
            .set(ctx, "world", self.clone().into_userdata(ctx))
            .unwrap();
        for (name, metatable) in [
            ("world", bindings::world::metatable as fn(Context) -> Table),
            ("components", bindings::components::metatable),
            ("resources", bindings::resources::metatable),
            #[cfg(not(target_os = "emscripten"))]
            ("assets", bindings::assets::metatable),
        ] {
            let data = UserData::new_static(&ctx, self.clone());
            data.set_metatable(&ctx, Some(ctx.singletons().get(ctx, metatable)));
            // The env is a read-only proxy to Lua; Rust writes its entries table directly.
            bindings::env_entries(ctx, env).set(ctx, name, data).unwrap();
        }
    }
}

/// Resource used to access the lua scripting engine.
///
/// Excluded from [`World`] serialization via [`SkipSerialize`]: the engine (Lua VM, executor,
/// compiled-script cache) is opaque, local runtime state that each machine rebuilds itself from the
/// same scripts. It is not simulation state and must never be sent over the wire. All authoritative
/// gameplay state must live in Rust-typed components, never in Lua-side globals.
#[derive(HasSchema, Clone)]
#[schema(no_default)]
#[type_data(SkipSerialize)]
pub struct LuaEngine {
    /// The thread-local task executor that is used to spawn any tasks that need access to the
    /// lua engine which can only be accessed on it's own thread.
    executor: ScriptExecutor,
    /// The lua engine state container.
    state: Arc<SendWrapper<EngineState>>,
}

/// Internal state for [`LuaEngine`].
struct EngineState {
    /// The Lua engine.
    lua: Mutex<Lua>,
    /// Persisted lua data we need stored in Rust, such as the environment table, world
    /// metatable, etc.
    data: LuaSingletons,
    /// Cache of the content IDs of loaded scripts, and their compiled lua closures.
    #[cfg(not(target_os = "emscripten"))]
    compiled_scripts: Mutex<HashMap<Cid, StashedClosure>>,
}

// TODO: Don't Use Function Pointers to Index Lua Singletons.
// Unfortunately, function pointers with different signatures may be unified by
// LLVM when activating, for intance, LTO, and that can cause unexpected behavior
// when using them as indexes into a HashMap for singletons.
/// Struct for accessing and initializing lua singletons.
///
/// This is stored in a lua global and accessed conveniently through our [`CtxExt`] trait
/// so that we can easily initialize lua tables and callbacks throughout our lua bindings.
pub struct LuaSingletons {
    singletons: Rc<AtomicCell<HashMap<usize, Box<dyn Any>>>>,
    /// Fuel budget for ONE script execution, see [`run_budgeted`].
    fuel_budget: Cell<u32>,
}
impl Default for LuaSingletons {
    fn default() -> Self {
        Self {
            singletons: Rc::new(AtomicCell::new(HashMap::default())),
            fuel_budget: Cell::new(DEFAULT_FUEL_BUDGET),
        }
    }
}
impl LuaSingletons {
    /// The fuel budget for one script execution (see [`run_budgeted`]).
    pub fn fuel_budget(&self) -> u32 {
        self.fuel_budget.get()
    }

    /// Set the fuel budget for one script execution (see [`run_budgeted`]).
    pub fn set_fuel_budget(&self, fuel: u32) {
        self.fuel_budget.set(fuel.max(1));
    }

    /// Fetch a lua singleton, initializing it if it has not yet been created.
    ///
    /// The singleton is defined by a function pointer that returns a stashable value.
    /// Public so external stage runners (embedding the lua machinery without
    /// `bones_lib::Session`) can fetch the shared environment/metatables.
    pub fn get<
        'gc,
        S: Fetchable<'gc, Fetched = T> + 'static,
        T: Stashable<'gc, Stashed = S> + Clone + Copy + 'gc,
    >(
        &self,
        ctx: Context<'gc>,
        singleton: fn(Context<'gc>) -> T,
    ) -> T {
        let map = self.singletons.borrow_mut();
        let id = singleton as usize;
        if let Some(entry) = map.get(&id) {
            let stashed = entry.downcast_ref::<S>().expect(
                "Encountered two functions with different return types and \
                the same function pointer.",
            );
            ctx.registry().fetch(stashed)
        } else {
            drop(map); // Make sure we don't deadlock
            let v = singleton(ctx);
            let stashed = ctx.registry().stash(&ctx, v);
            self.singletons.borrow_mut().insert(id, Box::new(stashed));
            v
        }
    }
}

impl Default for EngineState {
    fn default() -> Self {
        // Initialize an empty lua engine and our lua data.
        let mut lua = Lua::core();
        lua.try_enter(|ctx| {
            // Insert our lua singletons.
            ctx.globals().set(
                ctx,
                "luasingletons",
                UserData::new_static(&ctx, LuaSingletons::default()),
            )?;
            // Defence in depth: script envs never index the globals (see `bindings::env`), but
            // the stock `math` global (entropy-seeded `random`, platform-libm transcendentals)
            // must not be reachable even if that changes. `io`/`os` are never loaded
            // (`Lua::core`), `load`/`dofile`/`require` do not exist in piccolo.
            ctx.globals().set(ctx, "math", math_table(ctx))?;
            Ok(())
        })
        .unwrap();
        Self {
            lua: Mutex::new(lua),
            data: default(),
            #[cfg(not(target_os = "emscripten"))]
            compiled_scripts: default(),
        }
    }
}

impl Default for LuaEngine {
    /// Initialize the Lua engine.
    fn default() -> Self {
        // Make sure the compute task pool is initialized
        #[cfg(not(target_arch = "wasm32"))]
        ComputeTaskPool::init(TaskPool::new);

        #[cfg(not(target_arch = "wasm32"))]
        let executor = {
            let (send, recv) = async_channel::bounded(1);

            // Spawn the executor task that will be used for the lua engine.
            let pool = ComputeTaskPool::get();
            pool.spawn_local(async move {
                let executor = Arc::new(ThreadExecutor::new());
                send.try_send(executor.clone()).unwrap();

                let ticker = (*executor).ticker().unwrap();
                loop {
                    ticker.tick().await;
                }
            })
            .detach();
            pool.with_local_executor(|local| while local.try_tick() {});

            recv.try_recv().unwrap()
        };

        #[cfg(target_arch = "wasm32")]
        let executor = ScriptExecutor;

        LuaEngine {
            executor,
            state: Arc::new(SendWrapper::new(default())),
        }
    }
}

impl LuaEngine {
    /// Set the fuel (≈ VM instruction) budget for ONE script execution — a system closure run,
    /// a plugin's top-level load, or a console chunk. A script that exceeds it stops with a Lua
    /// error (see [`run_budgeted`]). Every peer of a session must use the same budget, or a
    /// script near the limit errors on some peers and not others. Default:
    /// [`DEFAULT_FUEL_BUDGET`].
    pub fn set_fuel_budget(&self, fuel: u32) {
        self.exec(|lua| lua.enter(|ctx| ctx.singletons().set_fuel_budget(fuel)));
    }

    /// The current per-execution fuel budget (see [`LuaEngine::set_fuel_budget`]).
    pub fn fuel_budget(&self) -> u32 {
        let mut fuel = 0;
        self.exec(|lua| fuel = lua.enter(|ctx| ctx.singletons().fuel_budget()));
        fuel
    }

    /// The engine's dedicated executor — external stage runners (games embedding the lua
    /// machinery without `bones_lib::Session`) need it to call [`LuaPlugin::load`].
    pub fn executor(&self) -> &ScriptExecutor {
        &self.executor
    }

    /// Access the lua engine to run code on it.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn exec<'a, F: FnOnce(&mut Lua) + Send + 'a>(&self, f: F) {
        let pool = ComputeTaskPool::get();

        // Create a new scope spawned on the lua engine thread.
        pool.scope_with_executor(false, Some(&self.executor), |scope| {
            scope.spawn_on_external(async {
                f(&mut self.state.lua.lock());
            });
        });
    }

    /// Access the lua engine to run code on it.
    ///
    /// wasm runs the closure directly: the build is single-threaded, the engine lives on the
    /// (only) main thread, and bevy_tasks is not linked on wasm at all (its wasm path is
    /// wasm-bindgen-based, which emscripten cannot load — see Cargo.toml). Behaviorally this
    /// matches what bevy_tasks' single-threaded pool would have done anyway: its
    /// `scope_with_executor` ignores the thread executor and drives spawned tasks to completion
    /// inline on a `LocalExecutor`.
    #[cfg(target_arch = "wasm32")]
    pub fn exec<'a, F: FnOnce(&mut Lua) + Send + 'a>(&self, f: F) {
        f(&mut self.state.lua.lock());
    }

    /// Run a lua script as a system on the given world.
    #[cfg(not(target_os = "emscripten"))]
    pub fn run_script_system(&self, world: &World, script: Handle<LuaScript>) {
        self.exec(|lua| {
            Frozen::<Freeze![&'freeze World]>::in_scope(world, |world| {
                // Wrap world reference so that it can be converted to lua userdata.
                let worldref = WorldRef(world);

                let executor = lua.try_enter(|ctx| {
                    // Fetch the env table
                    let env = self.state.data.get(ctx, bindings::env);

                    // Compile the script
                    let closure = worldref.with(|world| {
                        let asset_server = world.resource::<AssetServer>();
                        let cid = *asset_server
                            .store
                            .asset_ids
                            .get(&script.untyped())
                            .ok_or_else(|| {
                                tracing::warn!("Script asset not loaded.");
                                PrototypeError::Parser(ParseError {
                                    kind: piccolo::compiler::ParseErrorKind::EndOfStream {
                                        expected: None,
                                    },
                                    line_number: LineNumber(0),
                                })
                            })?;

                        let mut compiled_scripts = self.state.compiled_scripts.lock();
                        let closure = compiled_scripts.get(&cid);

                        Ok::<_, PrototypeError>(match closure {
                            Some(closure) => ctx.registry().fetch(closure),
                            None => {
                                let asset = asset_server.store.assets.get(&cid).unwrap();
                                let source = &asset.data.cast_ref::<LuaScript>().source;
                                // TODO: Provide a meaningfull name to loaded scripts.
                                let closure =
                                    Closure::load_with_env(ctx, None, source.as_bytes(), env)?;
                                compiled_scripts.insert(cid, ctx.registry().stash(&ctx, closure));

                                closure
                            }
                        })
                    })?;

                    // Insert the world ref into the global scope
                    worldref.add_to_env(ctx, env);

                    let ex = Executor::start(ctx, closure.into(), ());
                    let ex = ctx.registry().stash(&ctx, ex);
                    Ok(ex)
                });

                let result = match executor {
                    Ok(ex) => execute_budgeted::<()>(lua, &ex),
                    Err(e) => Err(e.into()),
                };
                if let Err(e) = result {
                    tracing::error!("{e}");
                }
            });
        });
    }
}

/// Default fuel budget for one script execution (see [`run_budgeted`]). One unit of fuel is
/// roughly one VM instruction (a Rust callback costs a few); a million is far beyond any per-tick
/// script (wargame's run in the low thousands) and stops a runaway loop after a few ms.
pub const DEFAULT_FUEL_BUDGET: u32 = 1_000_000;

/// Fuel granted per `Executor::step`. Garbage is collected between steps. A CONSTANT, so where a
/// budget error lands never depends on anything but the script and the budget.
const FUEL_PER_STEP: i32 = 4096;

/// Run `executor` to completion, but stop with an error once it has burned the engine's fuel
/// budget ([`LuaEngine::set_fuel_budget`], default [`DEFAULT_FUEL_BUDGET`]). This is what keeps a
/// `while true do end` from hanging the tick.
///
/// Deterministic by construction: fuel is charged per VM instruction / callback / concatenated
/// byte, never by time, and the step size is a constant — so every peer that runs the same
/// script on the same state errors at the same instruction, leaving identical partial effects.
///
/// A Rust panic inside the VM (a piccolo bug) is caught and returned as an error too, see
/// [`catch_lua_panic`].
pub fn run_budgeted(lua: &mut Lua, executor: &StashedExecutor) -> Result<(), anyhow::Error> {
    catch_lua_panic(|| {
        let budget = i64::from(lua.enter(|ctx| ctx.singletons().fuel_budget()));
        let mut used: i64 = 0;
        loop {
            let mut fuel = Fuel::with(FUEL_PER_STEP);
            let finished = lua.enter(|ctx| ctx.fetch(executor).step(ctx, &mut fuel));
            if finished {
                return Ok(());
            }
            let burned = i64::from(FUEL_PER_STEP - fuel.remaining());
            if burned <= 0 {
                // Not finished, yet made no progress (e.g. the main thread yielded): bail
                // instead of spinning.
                anyhow::bail!("lua script stalled (yielded outside a coroutine?)");
            }
            used += burned;
            if used >= budget {
                anyhow::bail!("lua script exceeded its instruction budget ({budget} fuel)");
            }
        }
    })?
}

/// [`run_budgeted`], then take the executor's return values (the budgeted counterpart of
/// `Lua::execute`).
pub fn execute_budgeted<R: for<'gc> FromMultiValue<'gc>>(
    lua: &mut Lua,
    executor: &StashedExecutor,
) -> Result<R, anyhow::Error> {
    run_budgeted(lua, executor)?;
    catch_lua_panic(|| lua.try_enter(|ctx| ctx.fetch(executor).take_result::<R>(ctx)?))?
        .map_err(Into::into)
}

/// Last line of defence: run `f` and turn a Rust panic into an error, so a piccolo bug in a
/// script path becomes a Lua error instead of taking down the server tick.
///
/// NATIVE ONLY in effect: wasm builds use `panic = "abort"` (wargame's emscripten build passes
/// `profile.dev.panic="abort"` with `-Zbuild-std=std,panic_abort`; there is no unwinding), so
/// there a panic still aborts the client. The real fix is that script paths return errors
/// instead of panicking — this only keeps the server alive. A peer that recovers from a panic
/// while another aborts has diverged anyway; the error is logged loudly for that reason.
pub fn catch_lua_panic<R>(f: impl FnOnce() -> R) -> Result<R, anyhow::Error> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|payload| {
        let msg = payload
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "<non-string panic payload>".to_string());
        tracing::error!("PANIC inside the lua VM (caught): {msg}");
        anyhow::format_err!("internal error: lua VM panicked: {msg}")
    })
}
