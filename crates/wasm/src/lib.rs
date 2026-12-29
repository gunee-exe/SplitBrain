//! The simulator as a WebAssembly module without generated glue; `web/src/engine/wasm.ts` is
//! the other side. See docs/DESIGN.md for the calls.
//!
//! [`calls`] is what the module can do, as safe functions from JSON to JSON. `abi` moves the
//! bytes in and out and holds all the unsafe code.
//!
//! A panic becomes a trap here, because this target aborts: the call throws in JavaScript, the
//! page reports it and starts over with a fresh instance. That includes panics inside a
//! simulated node, which natively are caught and reported as `node-panic`.
mod abi;
pub mod calls;
