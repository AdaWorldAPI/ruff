//! The runtime of Rust generated from Python by `ruff_python_lower`.
//!
//! Generated code is a function per Python function over [`Value`], with every
//! Python operation spelled as a call into this crate, so that a program's
//! arithmetic, truthiness, ordering, aliasing and evaluation order stay
//! Python's. Records are ids of a model; reading a field goes to a [`Host`],
//! which is the only door to data.
//!
//! What differs from `CPython`, on purpose:
//!
//! - Integers are 64-bit. An overflow is a `NotLoweredError`, never a wrap.
//! - A set iterates in insertion order. `CPython` iterates in hash order, which
//!   for strings changes from run to run, so no program may rely on it.
//! - A date has no time of day. What needs one is a `NotLoweredError`.
//!   Weekdays from `calendar` are plain integers, not members of an enum.
//! - An object is destroyed when nothing refers to it, but no `__del__` runs, and
//!   `__slots__` refuses nothing.
//! - A method or function the compiler could not lower raises
//!   `NotLoweredError` when it is reached. It never returns a value, and no
//!   `except` catches it.

pub mod builtins;
pub mod call;
pub mod class;
pub mod codebook;
pub mod context;
mod date;
mod domain;
pub mod format;
pub mod host;
mod iter;
pub mod lazy;
mod literal;
pub mod markup;
pub mod methods;
pub mod ops;
pub mod recordset;
pub mod regex;
mod settable;
mod sql;
pub mod translate;
mod value;

pub use call::{Args, Cell, Ctx, Flow, Func, Function, Method, Params, func, unbound};
pub use class::{Bind, Class, Instance, Member, Root};
pub use codebook::Name;
pub use context::Suspended;
pub use date::{Date, DateTime, RelativeDelta};
pub use domain::Domain;
pub use host::{FieldType, Host, MemoryHost};
pub use iter::{Iter, generator, iter};
pub use sql::Sql;
pub use value::{Dict, Env, Exc, Given, Key, R, Records, Set, Value};
