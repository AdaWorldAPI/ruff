//! Generator functions that run as far as they are asked to. Each has a stack of
//! its own, which it leaves at a `yield` and comes back to for the next item, so
//! that what it does falls between what its caller does just as in Python.

use corosensei::stack::DefaultStack;
use corosensei::{Coroutine, CoroutineResult, Yielder};

use crate::call::{pending, settled};
use crate::{Ctx, Exc, Iter, R, Value, iter};

/// What a generator may need, since methods call each other deeply and a debug
/// build needs much for each. Memory is taken only for what is used of it.
const STACK: usize = 128 << 20;

/// A generator between two items.
pub struct Generator(Option<Coroutine<(), Value, R<()>>>);

/// Where a generator gives its items.
pub struct Items<'a>(&'a Yielder<(), Value>);

impl Items<'_> {
    /// `yield item`.
    pub fn give(&self, item: Value) -> R<()> {
        // What a special method raised on the way here ends the generator, and
        // not whoever asked for the item.
        pending()?;
        self.0.suspend(item);
        Ok(())
    }

    /// `yield from items`.
    pub fn give_all(&self, items: &Value) -> R<()> {
        let mut items = iter(items)?;
        while let Some(item) = items.next()? {
            self.give(item)?;
        }
        Ok(())
    }
}

/// The result of a generator function: nothing of `run` happens before the
/// first item is asked for.
pub fn generator(ctx: &Ctx, run: impl FnOnce(&Ctx, &Items<'_>) -> R<()> + 'static) -> R {
    let ctx = ctx.clone();
    // Whatever it captures, only so much goes to the new stack by itself.
    let run = Box::new(run);
    let stack = DefaultStack::new(STACK)
        .map_err(|e| Exc::not_lowered(format!("no stack for a generator: {e}")))?;
    let run = Coroutine::with_stack(stack, move |items: &Yielder<(), Value>, ()| {
        run(&ctx, &Items(items))
    });
    Ok(Iter::Lazy(Generator(Some(run))).into_value())
}

impl Generator {
    /// Whether it is not at its end, and so has a program that it belongs to.
    pub(crate) fn goes_on(&self) -> bool {
        self.0.is_some()
    }

    pub(crate) fn next(&mut self) -> R<Option<Value>> {
        // And the other way round.
        pending()?;
        let Some(mut run) = self.0.take() else {
            return Ok(None);
        };
        match run.resume(()) {
            CoroutineResult::Yield(item) => {
                self.0 = Some(run);
                Ok(Some(item))
            }
            CoroutineResult::Return(done) => settled(done).map(|()| None).map_err(ended_early),
        }
    }
}

/// A `StopIteration` that leaves a generator is an error, not its end.
fn ended_early(e: Exc) -> Exc {
    if &*e.kind == "StopIteration" {
        return Exc::new("RuntimeError", "generator raised StopIteration");
    }
    e
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::generator;
    use crate::{Ctx, MemoryHost, Value, iter};

    /// A function of many local names hands all of them over.
    #[test]
    fn a_generator_captures_much() {
        let ctx = Ctx::new(Rc::new(MemoryHost::default()), &[], 12);
        let much = [7_i64; 512];
        let made = generator(&ctx, move |_, items| {
            items.give(Value::Int(much.iter().sum()))
        });
        let mut items = iter(&made.unwrap()).unwrap();
        assert!(items.next().unwrap().unwrap().py_eq(&Value::Int(7 * 512)));
        assert!(items.next().unwrap().is_none());
    }

    /// A tuple that is held twice at each of many levels is looked through once.
    #[test]
    fn what_a_module_keeps_may_be_shared() {
        let ctx = Ctx::new(Rc::new(MemoryHost::default()), &[], 12);
        let twice = |mut inner: Value| {
            for _ in 0..64 {
                inner = Value::tuple(vec![inner.clone(), inner]);
            }
            inner
        };
        assert!(ctx.global("plain", |_| Ok(twice(Value::None))).is_ok());
        let made = generator(&ctx, |_, items| items.give(Value::None));
        let refused = ctx.global("open", |_| Ok(twice(made.unwrap())));
        assert_eq!(&*refused.err().unwrap().kind, crate::value::NOT_LOWERED);
    }
}
