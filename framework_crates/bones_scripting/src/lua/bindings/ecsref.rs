use super::*;
// Natively `Ustr` arrives via the bones_lib prelude; the emscripten build (no asset machinery,
// ECS-only prelude) needs it directly.
#[cfg(target_os = "emscripten")]
use ustr::{ustr, Ustr};

/// A type data that can be used to specify a custom metatable to use for the type when it is
/// used in an [`EcsRef`] in the lua API.
#[derive(HasSchema)]
#[schema(no_clone, no_default)]
pub struct SchemaLuaEcsRefMetatable(pub fn(piccolo::Context) -> piccolo::Table);

/// A reference to an ECS-compatible value.
#[derive(Clone)]
pub struct EcsRef {
    /// The kind of reference.
    pub data: EcsRefData,
    /// The path to the desired field.
    pub path: Ustr,
}
impl Default for EcsRef {
    fn default() -> Self {
        #[derive(HasSchema, Clone, Default)]
        struct Void;
        Self {
            data: EcsRefData::Free(Rc::new(AtomicCell::new(SchemaBox::new(Void)))),
            path: default(),
        }
    }
}
impl<'gc> FromValue<'gc> for &'gc EcsRef {
    fn from_value(_ctx: Context<'gc>, value: Value<'gc>) -> Result<Self, piccolo::TypeError> {
        value.as_static_user_data::<EcsRef>()
    }
}

impl EcsRef {
    /// Borrow the value pointed to by the [`EcsRef`]
    pub fn borrow(&self) -> EcsRefBorrow<'_> {
        EcsRefBorrow {
            borrow: self.data.borrow(),
            path: self.path,
        }
    }

    /// Mutably borrow the value pointed to by the [`EcsRef`]
    pub fn borrow_mut(&self) -> EcsRefBorrowMut<'_> {
        EcsRefBorrowMut {
            borrow: self.data.borrow_mut(),
            path: self.path,
        }
    }

    /// Borrow the value pointed to by the [`EcsRef`], or an error if it is currently mutably
    /// borrowed — the form every Lua binding uses, so aliasing (`a.pos = a.vel` on one store,
    /// a script touching a resource its runner holds) is a Lua error, never a panic.
    pub fn try_borrow(&self) -> Result<EcsRefBorrow<'_>, EcsRefBorrowError> {
        Ok(EcsRefBorrow {
            borrow: self.data.try_borrow()?,
            path: self.path,
        })
    }

    /// Mutably borrow the value pointed to by the [`EcsRef`], or an error if it is currently
    /// borrowed (see [`try_borrow`][Self::try_borrow]).
    pub fn try_borrow_mut(&self) -> Result<EcsRefBorrowMut<'_>, EcsRefBorrowError> {
        Ok(EcsRefBorrowMut {
            borrow: self.data.try_borrow_mut()?,
            path: self.path,
        })
    }

    /// Convert into a lua value.
    pub fn into_value(self, ctx: Context) -> Value {
        let metatable = ctx.singletons().get(ctx, self.metatable_fn());
        let ecsref = UserData::new_static(&ctx, self);
        ecsref.set_metatable(&ctx, Some(metatable));
        ecsref.into()
    }
}

/// A borrow of an [`EcsRef`].
pub struct EcsRefBorrow<'a> {
    borrow: EcsRefBorrowKind<'a>,
    path: Ustr,
}

impl EcsRefBorrow<'_> {
    /// Get the [`SchemaRef`].
    pub fn schema_ref(&self) -> Result<SchemaRef<'_>, EcsRefBorrowError> {
        let b = self.borrow.schema_ref()?;
        let b = b
            .field_path(FieldPath(self.path))
            .ok_or(EcsRefBorrowError::FieldNotFound(self.path))?;
        Ok(b)
    }
}

/// A mutable borrow of an [`EcsRef`].
pub struct EcsRefBorrowMut<'a> {
    borrow: EcsRefBorrowMutKind<'a>,
    path: Ustr,
}

impl EcsRefBorrowMut<'_> {
    /// Get the [`SchemaRef`].
    pub fn schema_ref_mut(&mut self) -> Result<SchemaRefMut<'_>, EcsRefBorrowError> {
        let b = self.borrow.schema_ref_mut()?;
        let b = b
            .into_field_path(FieldPath(self.path))
            .ok_or(EcsRefBorrowError::FieldNotFound(self.path))?;
        Ok(b)
    }
}

/// The kind of value reference for [`EcsRef`].
#[derive(Clone)]
pub enum EcsRefData {
    /// A resource ref.
    Resource(AtomicUntypedResource),
    /// A component ref.
    Component(ComponentRef),
    /// An asset ref.
    #[cfg(not(target_os = "emscripten"))]
    Asset(AssetRef),
    /// A free-standing ref, not stored in the ECS.
    // TODO: use a `Gc` pointer instead of an Rc maybe.
    Free(Rc<AtomicCell<SchemaBox>>),
}

/// A kind of borrow into an [`EcsRef`].
pub enum EcsRefBorrowKind<'a> {
    Resource(Ref<'a, Option<SchemaBox>>),
    Component(ComponentBorrow<'a>),
    Free(Ref<'a, SchemaBox>),
    #[cfg(not(target_os = "emscripten"))]
    Asset(Option<MappedRef<'a, Cid, LoadedAsset, SchemaBox>>),
}

/// An error that occurs when borrowing an [`EcsRef`].
#[derive(Debug)]
pub enum EcsRefBorrowError {
    MissingResource,
    MissingComponent {
        entity: Entity,
        component_name: &'static str,
    },
    AssetNotLoaded,
    FieldNotFound(Ustr),
    /// The underlying resource/component store/value is already borrowed in a conflicting way.
    AlreadyBorrowed,
}
impl std::error::Error for EcsRefBorrowError {}
impl std::fmt::Display for EcsRefBorrowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EcsRefBorrowError::MissingComponent {
                entity,
                component_name,
            } => write!(
                f,
                "Cannot access variable because entity {entity:?} no longer has the \
                component `{component_name}`. This may happen if you remove the cmponent \
                while you still have a variable referencing the component data, and you \
                then try to access the component data through the variable."
            ),
            EcsRefBorrowError::AssetNotLoaded => write!(f, "Asset not loaded"),
            EcsRefBorrowError::FieldNotFound(field) => write!(f, "Field not found: {field}"),
            EcsRefBorrowError::MissingResource => {
                write!(f, "Resource not in world.")
            }
            EcsRefBorrowError::AlreadyBorrowed => write!(
                f,
                "Value is already borrowed (a script may not access a resource or component \
                store that is being read or written at the same time)."
            ),
        }
    }
}

impl EcsRefBorrowKind<'_> {
    /// Get the borrow as a [`SchemaRef`].
    ///
    /// Will return none if the value does not exist, such as an unloaded asset or a component
    /// that is not set for a given entity.
    pub fn schema_ref(&self) -> Result<SchemaRef<'_>, EcsRefBorrowError> {
        match self {
            EcsRefBorrowKind::Resource(r) => Ok(r
                .as_ref()
                .ok_or(EcsRefBorrowError::MissingResource)?
                .as_ref()),
            EcsRefBorrowKind::Component(c) => {
                c.borrow
                    .get_ref(c.entity)
                    .ok_or(EcsRefBorrowError::MissingComponent {
                        entity: c.entity,
                        component_name: &c.borrow.schema().full_name,
                    })
            }
            EcsRefBorrowKind::Free(f) => Ok(f.as_ref()),
            #[cfg(not(target_os = "emscripten"))]
            EcsRefBorrowKind::Asset(a) => a
                .as_ref()
                .map(|x| x.as_ref())
                .ok_or(EcsRefBorrowError::AssetNotLoaded),
        }
    }
}

/// A component borrow into an [`EcsRef`].
pub struct ComponentBorrow<'a> {
    pub borrow: Ref<'a, UntypedComponentStore>,
    pub entity: Entity,
}

/// A mutable component borrow into an [`EcsRef`].
pub struct ComponentBorrowMut<'a> {
    pub borrow: RefMut<'a, UntypedComponentStore>,
    pub entity: Entity,
}

/// A kind of mutable borrow of an [`EcsRef`].
pub enum EcsRefBorrowMutKind<'a> {
    Resource(RefMut<'a, Option<SchemaBox>>),
    Component(ComponentBorrowMut<'a>),
    Free(RefMut<'a, SchemaBox>),
    #[cfg(not(target_os = "emscripten"))]
    Asset(Option<MappedRefMut<'a, Cid, LoadedAsset, SchemaBox>>),
}

impl EcsRefBorrowMutKind<'_> {
    /// Get the borrow as a [`SchemaRefMut`].
    ///
    /// Will return none if the value does not exist, such as an unloaded asset or a component
    /// that is not set for a given entity.
    pub fn schema_ref_mut(&mut self) -> Result<SchemaRefMut<'_>, EcsRefBorrowError> {
        match self {
            EcsRefBorrowMutKind::Resource(r) => Ok(r
                .as_mut()
                .ok_or(EcsRefBorrowError::MissingResource)?
                .as_mut()),
            EcsRefBorrowMutKind::Component(c) => {
                c.borrow
                    .get_ref_mut(c.entity)
                    .ok_or(EcsRefBorrowError::MissingComponent {
                        entity: c.entity,
                        component_name: &c.borrow.schema().full_name,
                    })
            }
            EcsRefBorrowMutKind::Free(f) => Ok(f.as_mut()),
            #[cfg(not(target_os = "emscripten"))]
            EcsRefBorrowMutKind::Asset(a) => a
                .as_mut()
                .map(|x| x.as_mut())
                .ok_or(EcsRefBorrowError::AssetNotLoaded),
        }
    }
}

impl EcsRefData {
    /// Immutably borrow the data, or [`EcsRefBorrowError::AlreadyBorrowed`] on a conflict.
    pub fn try_borrow(&self) -> Result<EcsRefBorrowKind<'_>, EcsRefBorrowError> {
        Ok(match self {
            EcsRefData::Resource(resource) => EcsRefBorrowKind::Resource(
                resource
                    .try_borrow()
                    .ok_or(EcsRefBorrowError::AlreadyBorrowed)?,
            ),
            EcsRefData::Component(componentref) => EcsRefBorrowKind::Component(ComponentBorrow {
                borrow: componentref
                    .store
                    .try_borrow()
                    .ok_or(EcsRefBorrowError::AlreadyBorrowed)?,
                entity: componentref.entity,
            }),
            #[cfg(not(target_os = "emscripten"))]
            EcsRefData::Asset(assetref) => {
                EcsRefBorrowKind::Asset(assetref.server.try_get_untyped(assetref.handle))
            }
            EcsRefData::Free(rc) => {
                EcsRefBorrowKind::Free(rc.try_borrow().ok_or(EcsRefBorrowError::AlreadyBorrowed)?)
            }
        })
    }

    /// Mutably borrow the data, or [`EcsRefBorrowError::AlreadyBorrowed`] on a conflict.
    pub fn try_borrow_mut(&self) -> Result<EcsRefBorrowMutKind<'_>, EcsRefBorrowError> {
        Ok(match self {
            EcsRefData::Resource(resource) => EcsRefBorrowMutKind::Resource(
                resource
                    .try_borrow_mut()
                    .ok_or(EcsRefBorrowError::AlreadyBorrowed)?,
            ),
            EcsRefData::Component(componentref) => {
                EcsRefBorrowMutKind::Component(ComponentBorrowMut {
                    borrow: componentref
                        .store
                        .try_borrow_mut()
                        .ok_or(EcsRefBorrowError::AlreadyBorrowed)?,
                    entity: componentref.entity,
                })
            }
            #[cfg(not(target_os = "emscripten"))]
            EcsRefData::Asset(assetref) => {
                EcsRefBorrowMutKind::Asset(assetref.server.try_get_untyped_mut(assetref.handle))
            }
            EcsRefData::Free(rc) => EcsRefBorrowMutKind::Free(
                rc.try_borrow_mut()
                    .ok_or(EcsRefBorrowError::AlreadyBorrowed)?,
            ),
        })
    }

    /// Immutably borrow the data.
    pub fn borrow(&self) -> EcsRefBorrowKind<'_> {
        match self {
            EcsRefData::Resource(resource) => {
                let b = resource.as_ref().borrow();
                EcsRefBorrowKind::Resource(b)
            }
            EcsRefData::Component(componentref) => {
                let b = componentref.store.as_ref();
                EcsRefBorrowKind::Component(ComponentBorrow {
                    borrow: b.borrow(),
                    entity: componentref.entity,
                })
            }
            #[cfg(not(target_os = "emscripten"))]
            EcsRefData::Asset(assetref) => {
                let b = assetref.server.try_get_untyped(assetref.handle);
                EcsRefBorrowKind::Asset(b)
            }
            EcsRefData::Free(rc) => {
                let b = rc.as_ref();
                EcsRefBorrowKind::Free(b.borrow())
            }
        }
    }

    /// Mutably borrow the data.
    pub fn borrow_mut(&self) -> EcsRefBorrowMutKind<'_> {
        match self {
            EcsRefData::Resource(resource) => {
                let b = resource.borrow_mut();
                EcsRefBorrowMutKind::Resource(b)
            }
            EcsRefData::Component(componentref) => {
                let b = componentref.store.borrow_mut();
                EcsRefBorrowMutKind::Component(ComponentBorrowMut {
                    borrow: b,
                    entity: componentref.entity,
                })
            }
            #[cfg(not(target_os = "emscripten"))]
            EcsRefData::Asset(assetref) => {
                let b = assetref.server.try_get_untyped_mut(assetref.handle);
                EcsRefBorrowMutKind::Asset(b)
            }
            EcsRefData::Free(rc) => {
                let b = rc.borrow_mut();
                EcsRefBorrowMutKind::Free(b)
            }
        }
    }
}

/// A reference to component in an [`EcsRef`].
#[derive(Clone)]
pub struct ComponentRef {
    /// The component store.
    pub store: UntypedAtomicComponentStore,
    /// The entity to get the component data for.
    pub entity: Entity,
}

/// A reference to an asset in an [`EcsRef`]
#[cfg(not(target_os = "emscripten"))]
#[derive(Clone)]
pub struct AssetRef {
    /// The asset server handle.
    pub server: AssetServer,
    /// The kind of asset we are referencing.
    pub handle: UntypedHandle,
}

/// `vec:push()` — append a default-initialized element to a reflected schema vec and return an
/// [`EcsRef`] to it (`local row = list:push(); row.field = …`).
fn vec_push_callback(ctx: Context) -> Callback {
    Callback::from_fn(&ctx, move |ctx, _fuel, mut stack| {
        let this: &EcsRef = stack.consume(ctx)?;
        let idx = {
            let mut b = this.try_borrow_mut()?;
            let r = b.schema_ref_mut()?;
            match r.into_access_mut() {
                SchemaRefMutAccess::Vec(mut v) => {
                    let vec: &mut SchemaVec = &mut *v;
                    let Some(elem) = SchemaBox::try_default(vec.schema()) else {
                        return Err(anyhow::format_err!(
                            "push(): element type `{}` has no Default",
                            vec.schema().full_name
                        )
                        .into());
                    };
                    vec.push_box(elem);
                    vec.len() - 1
                }
                _ => return Err(anyhow::format_err!("push() on a non-vec ref").into()),
            }
        };
        let mut elem = this.clone();
        elem.path = ustr(&format!("{}.{idx}", this.path));
        stack.push_front(elem.into_value(ctx));
        Ok(CallbackReturn::Return)
    })
}

/// `enum_ref:variant()` — name of the currently selected variant; `enum_ref:variant("Name")` —
/// switch to that variant (payload default-initialized) and return the ref for chaining:
/// `local gi = q.inputs:push():variant("Collect"); gi.player = …`.
fn enum_variant_callback(ctx: Context) -> Callback {
    Callback::from_fn(&ctx, move |ctx, _fuel, mut stack| {
        let (this, name): (&EcsRef, Option<piccolo::String>) = stack.consume(ctx)?;
        match name {
            None => {
                let b = this.try_borrow()?;
                let r = b.schema_ref()?;
                match r.access() {
                    SchemaRefAccess::Enum(e) => {
                        let name = e.variant_name();
                        stack.push_front(Value::String(piccolo::String::from_slice(&ctx, name)));
                    }
                    _ => return Err(anyhow::format_err!("variant() on a non-enum ref").into()),
                }
            }
            Some(name) => {
                let name = std::str::from_utf8(name.as_bytes())
                    .map_err(|_| anyhow::format_err!("variant name must be utf-8"))?
                    .to_string();
                {
                    let mut b = this.try_borrow_mut()?;
                    let r = b.schema_ref_mut()?;
                    match r.into_access_mut() {
                        SchemaRefMutAccess::Enum(mut e) => {
                            // Validated before anything is dropped: a refused switch leaves the
                            // enum exactly as it was.
                            if let Err(err) = e.set_variant(&name) {
                                return Err(anyhow::format_err!(
                                    "variant(\"{name}\") on {}: {err}",
                                    e.schema().full_name
                                )
                                .into());
                            }
                        }
                        _ => {
                            return Err(
                                anyhow::format_err!("variant() on a non-enum ref").into()
                            )
                        }
                    }
                }
                let this = this.clone();
                stack.push_front(this.into_value(ctx));
            }
        }
        Ok(CallbackReturn::Return)
    })
}

pub fn metatable(ctx: Context) -> Table {
    let metatable = Table::new(&ctx);

    metatable
        .set(
            ctx,
            "__tostring",
            Callback::from_fn(&ctx, move |ctx, _fuel, mut stack| {
                let this: &EcsRef = stack.consume(ctx)?;

                let b = this.try_borrow()?;
                if let Ok(value) = b.schema_ref() {
                    let access = value.access();
                    stack.push_front(Value::String(piccolo::String::from_slice(
                        &ctx,
                        format!("{access:?}"),
                    )));
                }
                Ok(CallbackReturn::Return)
            }),
        )
        .unwrap();
    metatable
        .set(
            ctx,
            "__index",
            Callback::from_fn(&ctx, move |ctx, _fuel, mut stack| {
                let (this, key): (&EcsRef, lua::Value) = stack.consume(ctx)?;

                // Vec sugar: when the CURRENT ref is a schema vec, `len` and `push` are virtual
                // members (vecs have no named fields, so nothing can collide). `vec:push()`
                // appends a default-initialized element and returns a ref to it — together with
                // numeric indexing this lets scripts grow reflected vecs without Rust helpers.
                if let Value::String(keystr) = &key {
                    let kb = keystr.as_bytes();
                    if kb == b"len" || kb == b"push" {
                        let b = this.try_borrow()?;
                        if let Ok(r) = b.schema_ref() {
                            if let SchemaRefAccess::Vec(v) = r.access() {
                                if kb == b"len" {
                                    let vec: &SchemaVec = &v;
                                    stack.push_front(Value::Integer(vec.len() as i64));
                                    return Ok(CallbackReturn::Return);
                                }
                                drop(b);
                                let push_cb = ctx.singletons().get(ctx, vec_push_callback);
                                stack.push_front(push_cb.into());
                                return Ok(CallbackReturn::Return);
                            }
                        }
                    }
                    // Enum sugar: `variant` is a virtual member on enum refs (an enum's fields
                    // are its current variant's — a payload field named "variant" would shadow
                    // this, so don't name one that). Read: current variant name. Write:
                    // `ref:variant("Name")` switches variant and returns the ref for chaining.
                    if kb == b"variant" {
                        let b = this.try_borrow()?;
                        if let Ok(r) = b.schema_ref() {
                            if matches!(r.access(), SchemaRefAccess::Enum(_)) {
                                drop(b);
                                let cb = ctx.singletons().get(ctx, enum_variant_callback);
                                stack.push_front(cb.into());
                                return Ok(CallbackReturn::Return);
                            }
                        }
                    }
                }

                let mut newref = this.clone();
                newref.path = ustr(&format!("{}.{key}", this.path));
                let b = newref.try_borrow()?;

                match b.schema_ref()?.access() {
                    SchemaRefAccess::Primitive(p) => {
                        match p {
                            PrimitiveRef::Bool(b) => stack.push_front(Value::Boolean(*b)),
                            PrimitiveRef::U8(n) => stack.push_front(Value::Integer(*n as i64)),
                            PrimitiveRef::U16(n) => stack.push_front(Value::Integer(*n as i64)),
                            PrimitiveRef::U32(n) => stack.push_front(Value::Integer(*n as i64)),
                            PrimitiveRef::U64(n) => stack.push_front(Value::Integer(*n as i64)),
                            PrimitiveRef::U128(n) => stack.push_front(Value::Integer(*n as i64)),
                            PrimitiveRef::I8(n) => stack.push_front(Value::Integer(*n as i64)),
                            PrimitiveRef::I16(n) => stack.push_front(Value::Integer(*n as i64)),
                            PrimitiveRef::I32(n) => stack.push_front(Value::Integer(*n as i64)),
                            PrimitiveRef::I64(n) => stack.push_front(Value::Integer(*n)),
                            PrimitiveRef::I128(n) => stack.push_front(Value::Integer(*n as i64)),
                            PrimitiveRef::F32(n) => stack.push_front(Value::Number(*n as f64)),
                            PrimitiveRef::F64(n) => stack.push_front(Value::Number(*n)),
                            PrimitiveRef::String(s) => stack
                                .push_front(Value::String(piccolo::String::from_slice(&ctx, s))),
                            // Opaque values stay refs (e.g. `Ustr`, assigned via `__newindex`).
                            PrimitiveRef::Opaque { .. } => {
                                stack.push_front(newref.clone().into_value(ctx))
                            }
                        }
                    }
                    _ => {
                        stack.push_front(newref.clone().into_value(ctx));
                    }
                }

                Ok(CallbackReturn::Return)
            }),
        )
        .unwrap();
    metatable
        .set(
            ctx,
            "__newindex",
            Callback::from_fn(&ctx, move |ctx, _fuel, mut stack| {
                let (this, key, newvalue): (&EcsRef, lua::Value, lua::Value) =
                    stack.consume(ctx)?;

                let mut this = this.clone();
                this.path = ustr(&format!("{}.{key}", this.path));

                // A reflected (userdata) right-hand side is snapshotted into a box BEFORE the
                // target is borrowed mutably: `a.pos = a.vel` reads and writes the SAME component
                // store / resource cell, and holding both borrows at once would conflict.
                let rhs_box: Option<SchemaBox> = match newvalue {
                    Value::UserData(data) => match data.downcast_static::<EcsRef>() {
                        Ok(rhs) => {
                            let rb = rhs.try_borrow()?;
                            let rhs_ref = rb.schema_ref()?;
                            Some(rhs_ref.try_clone_into_box().ok_or_else(|| {
                                anyhow::format_err!(
                                    "cannot assign a `{}`: the type is not cloneable",
                                    rhs_ref.schema().full_name
                                )
                            })?)
                        }
                        Err(_) => None,
                    },
                    _ => None,
                };

                let mut b = this.try_borrow_mut()?;
                let mut this_ref = b.schema_ref_mut()?;

                match this_ref.access_mut() {
                    SchemaRefMutAccess::Struct(_)
                    | SchemaRefMutAccess::Vec(_)
                    | SchemaRefMutAccess::Enum(_)
                    | SchemaRefMutAccess::Map(_) => {
                        let Some(rhs) = &rhs_box else {
                            return Err(anyhow::format_err!(
                                "cannot assign a plain Lua value to `{}` (a `{}`): expected a \
                                reflected value",
                                this.path,
                                this_ref.schema().full_name
                            )
                            .into());
                        };
                        let newvalue_ref = rhs.as_ref();

                        // If the current and new ref are asset handles (no asset machinery
                        // on emscripten — plain write there)
                        #[cfg(not(target_os = "emscripten"))]
                        if this_ref
                            .schema()
                            .type_data
                            .get::<SchemaAssetHandle>()
                            .is_some()
                            && newvalue_ref
                                .schema()
                                .type_data
                                .get::<SchemaAssetHandle>()
                                .is_some()
                        {
                            // SOUND: the `SchemaAssetHandle` type data asserts that these types
                            // are represented by `UntypedHandle`. Additionally, `SchemaAssetHandle`
                            // cannot be constructed outside the crate due to private fields, so it
                            // cannot be added to non-conforming types.
                            unsafe {
                                *this_ref.cast_mut_unchecked::<UntypedHandle>() =
                                    *newvalue_ref.cast_unchecked::<UntypedHandle>()
                            }
                        } else {
                            // If we are not dealing with asset handles
                            // Attempt to write the new value (schemas must match; the rhs was
                            // cloned above, so the shared schema has a clone_fn).
                            this_ref.write(newvalue_ref)?;
                        }
                        #[cfg(target_os = "emscripten")]
                        this_ref.write(newvalue_ref)?;
                    }
                    SchemaRefMutAccess::Primitive(p) => match (p, newvalue) {
                        (PrimitiveRefMut::Bool(b), Value::Boolean(newb)) => *b = newb,
                        (PrimitiveRefMut::U8(n), Value::Integer(newi)) => {
                            *n = int_in_range(newi, "u8")?
                        }
                        (PrimitiveRefMut::U16(n), Value::Integer(newi)) => {
                            *n = int_in_range(newi, "u16")?
                        }
                        (PrimitiveRefMut::U32(n), Value::Integer(newi)) => {
                            *n = int_in_range(newi, "u32")?
                        }
                        (PrimitiveRefMut::U64(n), Value::Integer(newi)) => {
                            *n = int_in_range(newi, "u64")?
                        }
                        (PrimitiveRefMut::U128(n), Value::Integer(newi)) => {
                            *n = int_in_range(newi, "u128")?
                        }
                        (PrimitiveRefMut::I8(n), Value::Integer(newi)) => {
                            *n = int_in_range(newi, "i8")?
                        }
                        (PrimitiveRefMut::I16(n), Value::Integer(newi)) => {
                            *n = int_in_range(newi, "i16")?
                        }
                        (PrimitiveRefMut::I32(n), Value::Integer(newi)) => {
                            *n = int_in_range(newi, "i32")?
                        }
                        (PrimitiveRefMut::I64(n), Value::Integer(newi)) => *n = newi,
                        (PrimitiveRefMut::I128(n), Value::Integer(newi)) => *n = newi.into(),
                        (PrimitiveRefMut::F32(n), Value::Number(newf)) => *n = newf as f32,
                        (PrimitiveRefMut::F64(n), Value::Number(newf)) => *n = newf,
                        (PrimitiveRefMut::F32(n), Value::Integer(newi)) => *n = newi as f32,
                        (PrimitiveRefMut::F64(n), Value::Integer(newi)) => *n = newi as f64,
                        (PrimitiveRefMut::String(s), Value::String(news)) => {
                            if let Ok(news) = news.to_str() {
                                s.clear();
                                s.push_str(news);
                            } else {
                                return Err(
                                    anyhow::format_err!("Non UTF-8 string assignment.").into()
                                );
                            }
                        }
                        (PrimitiveRefMut::Opaque { mut schema_ref, .. }, value) => {
                            let type_name = schema_ref.schema().full_name;
                            // Special handling for `Ustr`
                            if let Ok(ustr) = schema_ref.reborrow().try_cast_mut::<Ustr>() {
                                if let Value::String(s) = value {
                                    *ustr = s.to_str()?.into()
                                } else if let Some(rhs) = &rhs_box {
                                    let value_ref = rhs.as_ref();
                                    if let Ok(value) = value_ref.try_cast::<Ustr>() {
                                        *ustr = *value;
                                    } else if let Ok(value) = value_ref.try_cast::<String>() {
                                        *ustr = value.as_str().into();
                                    } else {
                                        return Err(anyhow::format_err!(
                                            "cannot assign a `{}` to a Ustr",
                                            value_ref.schema().full_name
                                        )
                                        .into());
                                    }
                                } else {
                                    return Err(anyhow::format_err!(
                                        "cannot assign this Lua value to a Ustr"
                                    )
                                    .into());
                                }
                            } else {
                                return Err(anyhow::format_err!(
                                    "cannot assign to `{}`: opaque type `{type_name}` is not \
                                    writable from Lua",
                                    this.path
                                )
                                .into());
                            }
                        }
                        _ => return Err(anyhow::format_err!("Invalid type").into()),
                    },
                }

                Ok(CallbackReturn::Return)
            }),
        )
        .unwrap();

    metatable
}

/// Checked Lua-integer → Rust-integer narrowing for `__newindex`: an out-of-range value (a `u32`
/// health going to -1, a `u8` set to 300) is a Lua error, never a panic or a silent wrap.
fn int_in_range<T: TryFrom<i64>>(v: i64, ty: &str) -> Result<T, anyhow::Error> {
    T::try_from(v).map_err(|_| anyhow::format_err!("integer {v} out of range for {ty}"))
}
