//! The deterministic `math` table every script environment gets.
//!
//! Scripts run inside the rolled-back, predicted tick on every peer (native server, wasm
//! clients), so every result must be bit-identical across targets:
//! - transcendentals (`sin`, `cos`, `exp`, `log`, ...) go through the pure-Rust `libm` crate
//!   instead of `f64::sin` etc., which call the PLATFORM libm (Apple, emscripten's musl, bionic);
//! - `sqrt`, `floor`, `ceil`, `abs` and `fmod` are exact IEEE operations, so any implementation
//!   gives the same bits;
//! - there is no `math.random` / `math.randomseed`. Stock piccolo seeds its RNG from OS entropy,
//!   and the RNG lives in the VM, outside the rollback snapshot. Scripts that need randomness keep
//!   an RNG state in a reflected resource and step it themselves (wargame's `ModeState.rng` LCG).
//!
//! The Lua `^` operator is made deterministic separately, in the vendored piccolo
//! (`libm::pow`; see `vendor/piccolo/PATCHES.md`).

use piccolo::{
    constant::float_to_integer, raw_ops, Callback, CallbackReturn, Context, FromMultiValue,
    IntoMultiValue, IntoValue, Table, Value, Variadic,
};

fn callback<'gc, A, R>(
    ctx: Context<'gc>,
    name: &'static str,
    f: impl Fn(A) -> Result<R, String> + 'static,
) -> Callback<'gc>
where
    A: FromMultiValue<'gc>,
    R: IntoMultiValue<'gc>,
{
    Callback::from_fn(&ctx, move |ctx, _fuel, mut stack| {
        let args = stack.consume(ctx)?;
        match f(args) {
            Ok(res) => {
                stack.replace(ctx, res);
                Ok(CallbackReturn::Return)
            }
            Err(msg) => Err(format!("bad argument to 'math.{name}': {msg}")
                .into_value(ctx)
                .into()),
        }
    })
}

/// A float result as an integer when it is integral and fits (Lua 5.4 `floor`/`ceil`).
fn int_if_fits<'gc>(f: f64) -> Value<'gc> {
    match float_to_integer(f) {
        Some(i) => Value::Integer(i),
        None => Value::Number(f),
    }
}

fn number<'gc>(v: Value<'gc>) -> Result<Value<'gc>, String> {
    match v {
        Value::Integer(_) | Value::Number(_) => Ok(v),
        other => other
            .to_number()
            .map(Value::Number)
            .ok_or_else(|| format!("number expected, got {}", other.type_name())),
    }
}

/// Build the deterministic `math` table.
pub fn math_table<'gc>(ctx: Context<'gc>) -> Table<'gc> {
    let math = Table::new(&ctx);
    let set = |name: &'static str, v: Value<'gc>| {
        math.set(ctx, name, v).unwrap();
    };

    set("pi", Value::Number(std::f64::consts::PI));
    set("huge", Value::Number(f64::INFINITY));
    set("maxinteger", Value::Integer(i64::MAX));
    set("mininteger", Value::Integer(i64::MIN));

    macro_rules! unary_libm {
        ($($name:literal => $f:path),* $(,)?) => {$(
            set($name, callback(ctx, $name, |x: f64| Ok($f(x))).into());
        )*};
    }
    unary_libm! {
        "sin" => libm::sin,
        "cos" => libm::cos,
        "tan" => libm::tan,
        "asin" => libm::asin,
        "acos" => libm::acos,
        "exp" => libm::exp,
        "sqrt" => libm::sqrt,
    }

    set(
        "atan",
        callback(ctx, "atan", |(y, x): (f64, Option<f64>)| {
            Ok(libm::atan2(y, x.unwrap_or(1.0)))
        })
        .into(),
    );
    set(
        "log",
        callback(ctx, "log", |(x, base): (f64, Option<f64>)| {
            Ok(match base {
                None => libm::log(x),
                Some(b) if b == 2.0 => libm::log2(x),
                Some(b) if b == 10.0 => libm::log10(x),
                Some(b) => libm::log(x) / libm::log(b),
            })
        })
        .into(),
    );
    set(
        "deg",
        callback(ctx, "deg", |x: f64| Ok(x * (180.0 / std::f64::consts::PI))).into(),
    );
    set(
        "rad",
        callback(ctx, "rad", |x: f64| Ok(x * (std::f64::consts::PI / 180.0))).into(),
    );

    set(
        "abs",
        callback(ctx, "abs", |v: Value| {
            Ok(match number(v)? {
                // Lua 5.4: `math.abs(math.mininteger) == math.mininteger` (wraps).
                Value::Integer(i) => Value::Integer(i.wrapping_abs()),
                Value::Number(n) => Value::Number(n.abs()),
                other => other,
            })
        })
        .into(),
    );
    set(
        "floor",
        callback(ctx, "floor", |v: Value| {
            Ok(match number(v)? {
                Value::Number(n) => int_if_fits(libm::floor(n)),
                i => i,
            })
        })
        .into(),
    );
    set(
        "ceil",
        callback(ctx, "ceil", |v: Value| {
            Ok(match number(v)? {
                Value::Number(n) => int_if_fits(libm::ceil(n)),
                i => i,
            })
        })
        .into(),
    );
    set(
        "fmod",
        callback(ctx, "fmod", |(a, b): (Value, Value)| {
            Ok(match (number(a)?, number(b)?) {
                (Value::Integer(a), Value::Integer(b)) => {
                    if b == 0 {
                        return Err("zero".into());
                    }
                    // C `fmod` semantics (sign of the dividend); `wrapping_rem` makes
                    // `mininteger, -1` yield 0 instead of overflowing.
                    Value::Integer(a.wrapping_rem(b))
                }
                (a, b) => {
                    // Rust's f64 `%` IS IEEE fmod: exact, so identical on every target.
                    Value::Number(a.to_number().unwrap() % b.to_number().unwrap())
                }
            })
        })
        .into(),
    );
    set(
        "modf",
        callback(ctx, "modf", |x: f64| {
            let int = if x >= 0.0 {
                libm::floor(x)
            } else {
                libm::ceil(x)
            };
            let frac = if x.is_infinite() { 0.0 } else { x - int };
            Ok((int, frac))
        })
        .into(),
    );
    set(
        "tointeger",
        callback(ctx, "tointeger", |v: Value| {
            Ok(match v {
                Value::Integer(i) => Value::Integer(i),
                Value::Number(n) => float_to_integer(n).map_or(Value::Nil, Value::Integer),
                _ => Value::Nil,
            })
        })
        .into(),
    );
    set(
        "type",
        callback(ctx, "type", |v: Value| {
            Ok(match v {
                Value::Integer(_) => Some("integer"),
                Value::Number(_) => Some("float"),
                _ => None,
            })
        })
        .into(),
    );
    set(
        "ult",
        callback(ctx, "ult", |(a, b): (i64, i64)| Ok((a as u64) < (b as u64))).into(),
    );

    fn extremum<'gc>(
        args: Variadic<Vec<Value<'gc>>>,
        pick_rhs: fn(Value<'gc>, Value<'gc>) -> Option<bool>,
    ) -> Result<Value<'gc>, String> {
        let mut it = args.into_iter();
        let mut best = number(it.next().ok_or("number expected, got no value")?)?;
        for v in it {
            let v = number(v)?;
            if pick_rhs(best, v).ok_or("not comparable")? {
                best = v;
            }
        }
        Ok(best)
    }
    set(
        "max",
        callback(ctx, "max", |args: Variadic<Vec<Value>>| {
            extremum(args, |best, v| raw_ops::less_than(best, v))
        })
        .into(),
    );
    set(
        "min",
        callback(ctx, "min", |args: Variadic<Vec<Value>>| {
            extremum(args, |best, v| raw_ops::less_than(v, best))
        })
        .into(),
    );

    math
}
