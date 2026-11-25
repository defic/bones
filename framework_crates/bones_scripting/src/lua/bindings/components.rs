use super::*;

pub fn metatable(ctx: Context) -> Table {
    let metatable = Table::new(&ctx);
    metatable
        .set(
            ctx,
            "__tostring",
            Callback::from_fn(&ctx, |ctx, _fuel, mut stack| {
                stack.push_front(
                    piccolo::String::from_static(&ctx, "Components { insert, remove, get }").into(),
                );
                Ok(CallbackReturn::Return)
            }),
        )
        .unwrap();
    metatable
        .set(ctx, "__newindex", ctx.singletons().get(ctx, no_newindex))
        .unwrap();

    let get_callback = ctx.registry().stash(
        &ctx,
        Callback::from_fn(&ctx, |ctx, _fuel, mut stack| {
            let (world, entity_ecsref, schema): (&WorldRef, &EcsRef, UserData) =
                stack.consume(ctx)?;

            let entity = entity_arg(entity_ecsref)?;

            let schema = *schema.downcast_static::<&Schema>()?;

            let store = with_world(world, |world| {
                let store = world.components.get_cell_by_schema(schema);
                Ok::<_, anyhow::Error>(store)
            })?;

            let ecsref = EcsRef {
                data: EcsRefData::Component(ComponentRef { store, entity }),
                path: default(),
            };

            // Return nil if the component is not present
            if ecsref.try_borrow()?.schema_ref().is_err() {
                stack.replace(ctx, Value::Nil);
                return Ok(CallbackReturn::Return);
            }

            let ecsref = ecsref.into_value(ctx);
            stack.replace(ctx, ecsref);

            Ok(CallbackReturn::Return)
        }),
    );
    let insert_callback = ctx.registry().stash(
        &ctx,
        Callback::from_fn(&ctx, |ctx, _fuel, mut stack| {
            let (world, entity_ecsref, value_ecsref): (&WorldRef, &EcsRef, &EcsRef) =
                stack.consume(ctx)?;

            let entity = entity_arg(entity_ecsref)?;

            let value = {
                let b = value_ecsref.try_borrow()?;
                let value = b.schema_ref()?;
                value.try_clone_into_box().ok_or_else(|| {
                    anyhow::format_err!(
                        "components:insert: `{}` is not cloneable",
                        value.schema().full_name
                    )
                })?
            };

            with_world(world, |world| {
                let store = world.components.get_by_schema(value.schema());
                let mut store = store
                    .try_borrow_mut()
                    .ok_or_else(|| anyhow::format_err!("component store is already borrowed"))?;
                store.try_insert_box(entity, value)?;
                Ok::<_, anyhow::Error>(())
            })?;

            Ok(CallbackReturn::Return)
        }),
    );
    let remove_callback = ctx.registry().stash(
        &ctx,
        Callback::from_fn(&ctx, |ctx, _fuel, mut stack| {
            let (world, entity_ecsref, schema): (&WorldRef, &EcsRef, UserData) =
                stack.consume(ctx)?;

            let entity = entity_arg(entity_ecsref)?;

            let schema = *schema.downcast_static::<&Schema>()?;

            with_world(world, |world| {
                let store = world.components.get_by_schema(schema);
                let mut store = store
                    .try_borrow_mut()
                    .ok_or_else(|| anyhow::format_err!("component store is already borrowed"))?;
                store.remove_box(entity);
                Ok::<_, anyhow::Error>(())
            })?;

            Ok(CallbackReturn::Return)
        }),
    );

    metatable
        .set(
            ctx,
            "__index",
            Callback::from_fn(&ctx, move |ctx, _fuel, mut stack| {
                let (_world, key): (&WorldRef, lua::Value) = stack.consume(ctx)?;

                if let Value::String(key) = key {
                    #[allow(clippy::single_match)]
                    match key.as_bytes() {
                        b"get" => {
                            stack.push_front(ctx.registry().fetch(&get_callback).into());
                        }
                        b"insert" => {
                            stack.push_front(ctx.registry().fetch(&insert_callback).into());
                        }
                        b"remove" => {
                            stack.push_front(ctx.registry().fetch(&remove_callback).into());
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
