# piccolo 0.3.3, vendored and patched for bones

This is piccolo 0.3.3 from crates.io (upstream git `9d4906be78959db2194f1fdc29e0b4eccde81134`).
Scripts run inside the deterministic, rolled-back game tick on every peer, so the VM must be:
- **bit-identical across targets** (native server, wasm clients);
- **unable to panic or hang** on any script input.

Every change is marked `PATCH(bones)` in the source. `tests/scripts/bones_patches.lua` covers
them, and so do the bones_scripting tests (`lua_determinism`, `lua_budget`, `lua_hostile`).

| File | Change | Why |
|---|---|---|
| `src/constant.rs` | Integer `%` uses `wrapping_rem` plus a sign fix (Lua 5.4). | Upstream `((a % b) + b) % b` panicked on `mininteger % -1` (in the VM *and* in compile-time constant folding) and overflowed on `-1 % mininteger`. |
| `src/constant.rs` | Float `%` is `fmod`, shifted into the divisor's sign. | Lua 5.4 semantics (upstream's `+ b` rounding lost tiny remainders). |
| `src/constant.rs` | Integer `//` floors. | Upstream truncated (`-7 // 2 == -3`). **Semantic change**: now `-4`, as in Lua. |
| `src/constant.rs` | `^` uses `libm::pow`. | `f64::powf` calls the platform libm (Apple / emscripten musl / bionic), which is not bit-identical across targets. |
| `src/constant.rs` | `<<`/`>>` follow Lua 5.4: \|n\| ≥ 64 gives 0, and a negative count reverses direction. | Rust `<<` panics (debug) or masks the count (release). |
| `src/constant.rs` | Float→int conversion checks the range (`float_to_integer`, public). | `(a as i64) as f64 == a` accepted 2^63, which saturates to `i64::MAX`. |
| `src/thread/vm.rs` | Integer numeric `for` uses Lua 5.4's precomputed iteration count, and a zero step is an error. | `index + step` overflowed near `maxinteger`: debug panic, release infinite loop. |
| `src/thread/vm.rs` | `..` charges 1 fuel per 64 bytes built. | Fuel budgets then bound string allocation too. |
| `src/string.rs` | `..` results are capped at 1 MiB (`MAX_CONCAT_LEN`). | `s = s .. s` doubling allocated without bound. |
| `src/compiler/register_allocator.rs` | `push` iterates in u16. | `rbegin + size` overflowed u8 when a block ended at register 256 (debug panic on deeply nested table constructors). |
| `src/compiler/parser.rs` | `MAX_RECURSION` lowered from 200 to 100. | At 200, nesting overflowed a 2 MiB thread stack in debug builds (an uncatchable abort) before the guard fired. It stays count-based so every peer accepts or rejects the same source. |
| `src/string.rs` | `(&*ptr).len()` | Fixes a deny-by-default lint on newer toolchains. Path dependencies do not get `--cap-lints`. |
| `src/lib.rs` | `#![allow(warnings)]` | Vendored code; keeps game builds quiet. |
| `Cargo.toml` | Adds `libm`. Drops the dev-deps (clap, rustyline) along with `examples/` and the CI files. | Path dependencies resolve their dev-deps into the lockfile. |

Not changed:
- Table hashing still uses a per-process random `ahash` seed, and the stdlib `math.random` is still entropy-seeded.
- bones never exposes `pairs`/`next` or the stdlib `math`. The script env is a read-only whitelist, see `bones_scripting/src/lua/bindings.rs`.

Upgrading piccolo means re-applying these patches. Grep for `PATCH(bones)`.
