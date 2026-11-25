use super::*;

pub fn metatable(ctx: Context) -> Table {
    let metatable = Table::new(&ctx);
    metatable
        .set(ctx, "__newindex", ctx.singletons().get(ctx, no_newindex))
        .unwrap();
    metatable
        .set(
            ctx,
            "__tostring",
            Callback::from_fn(&ctx, |ctx, _fuel, mut stack| {
                stack.push_front(piccolo::String::from_static(&ctx, "Assets { root, get }").into());
                Ok(CallbackReturn::Return)
            }),
        )
        .unwrap();

    let get_callback = ctx.registry().stash(
        &ctx,
        Callback::from_fn(&ctx, move |ctx, _fuel, mut stack| {
            let (world, ecsref): (&WorldRef, &EcsRef) = stack.consume(ctx)?;

            let b = ecsref.try_borrow()?;
            let handle = *b.schema_ref()?.try_cast::<UntypedHandle>()?;
            drop(b);

            // Games without an asset server (embedded scripts) get a Lua error, not a panic.
            let server = with_world(world, |world| {
                Ok((*world
                    .resources
                    .get::<AssetServer>()
                    .ok_or_else(|| anyhow::format_err!("no AssetServer in this world"))?)
                .clone())
            })?;
            let assetref = EcsRef {
                data: EcsRefData::Asset(AssetRef { server, handle }),
                path: default(),
            }
            .into_value(ctx);
            stack.push_front(assetref);

            Ok(CallbackReturn::Return)
        }),
    );

    metatable
        .set(
            ctx,
            "__index",
            Callback::from_fn(&ctx, move |ctx, _fuel, mut stack| {
                let (world, key): (&WorldRef, lua::Value) = stack.consume(ctx)?;

                if let Value::String(key) = key {
                    #[allow(clippy::single_match)]
                    match key.as_bytes() {
                        b"root" => {
                            let server = with_world(world, |world| {
                                Ok((*world.resources.get::<AssetServer>().ok_or_else(|| {
                                    anyhow::format_err!("no AssetServer in this world")
                                })?)
                                .clone())
                            })?;
                            let root = server.core().root;
                            let assetref = EcsRef {
                                data: EcsRefData::Asset(AssetRef {
                                    server,
                                    handle: root,
                                }),
                                path: default(),
                            }
                            .into_value(ctx);
                            stack.push_front(assetref);
                        }
                        b"get" => {
                            stack.push_front(ctx.registry().fetch(&get_callback).into());
                        }
                        _ => (),
                    }
                }

                Ok(CallbackReturn::Return)
            }),
        )
        .unwrap();

    metatable
}
