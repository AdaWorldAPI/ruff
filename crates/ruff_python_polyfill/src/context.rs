//! `with`: context managers as an entry and an exit.

use std::cell::RefCell;
use std::rc::Rc;

use crate::call::{Args, Ctx, Flow};
use crate::value::{Exc, R, Value};

/// `__exit__`: takes what the body raised, and says whether that ends there.
pub type Exit = Box<dyn FnOnce(&Ctx, Option<Exc>) -> R<bool>>;

/// What `__enter__` gives, and the exit that belongs to it.
pub struct Entered {
    pub value: Value,
    pub exit: Exit,
}

type Enter = Box<dyn FnOnce(&Ctx) -> R<Entered>>;

/// A context manager.
pub enum Manager {
    /// One that can be entered once.
    Once(RefCell<Option<Enter>>),
    /// `contextlib.nullcontext(value)`.
    Null(Value),
    /// `contextlib.suppress(*exceptions)`: the kinds that end there.
    Suppress(Vec<&'static str>),
}

/// A context manager from its `__enter__`, which can be entered once.
pub fn manager(enter: impl FnOnce(&Ctx) -> R<Entered> + 'static) -> Value {
    let enter = RefCell::new(Some(Box::new(enter) as Enter));
    Value::Manager(Rc::new(Manager::Once(enter)))
}

/// A context manager that does nothing on entry and `exit` at the end, whatever
/// the body raised.
pub fn leaving(
    enter: impl FnOnce(&Ctx) -> R<()> + 'static,
    exit: impl FnOnce(&Ctx) -> R<()> + 'static,
) -> Value {
    manager(|ctx| {
        enter(ctx)?;
        Ok(Entered {
            value: Value::None,
            exit: Box::new(|ctx, _| exit(ctx).map(|()| false)),
        })
    })
}

type Resume = Box<dyn FnOnce(&Ctx, Option<Exc>) -> R<Flow>>;

/// A function with `contextlib.contextmanager`, stopped where it yields.
pub struct Suspended {
    pub value: Value,
    resume: Resume,
}

/// How far a part of such a function came.
pub enum Entry {
    /// To its `yield`.
    At(Suspended),
    /// To its end, without one.
    Left(Flow),
}

impl Entry {
    /// How a part ended that did not come to a `yield`.
    pub fn left(self) -> Flow {
        match self {
            Self::At(_) => Flow::Next,
            Self::Left(flow) => flow,
        }
    }
}

impl Suspended {
    pub fn new(value: Value, resume: impl FnOnce(&Ctx, Option<Exc>) -> R<Flow> + 'static) -> Self {
        Self {
            value,
            resume: Box::new(resume),
        }
    }

    /// Go on after the `yield`, which raises `thrown`.
    pub fn resume(self, ctx: &Ctx, thrown: Option<Exc>) -> R<Flow> {
        (self.resume)(ctx, thrown)
    }
}

/// What a function with `contextlib.contextmanager` returns: nothing of it runs
/// before the `with` does.
pub fn generator(run: impl FnOnce(&Ctx) -> R<Entry> + 'static) -> Value {
    manager(|ctx| {
        let Entry::At(at) = run(ctx)? else {
            return Err(no_yield());
        };
        Ok(Entered {
            value: at.value,
            exit: Box::new(|ctx, thrown| {
                // It ended without raising that again.
                let ends = thrown.is_some();
                (at.resume)(ctx, thrown).map(|_| ends)
            }),
        })
    })
}

fn no_yield() -> Exc {
    Exc::new("RuntimeError", "generator didn't yield")
}

/// A `raise` alone where no exception is handled.
pub fn nothing_to_raise() -> Exc {
    Exc::new("RuntimeError", "No active exception to reraise")
}

pub fn second_yield() -> Exc {
    Exc::new("RuntimeError", "generator didn't stop")
}

/// Enter a context manager.
pub fn enter(ctx: &Ctx, value: &Value) -> R<Entered> {
    match value {
        Value::Manager(manager) => match &**manager {
            Manager::Once(enter) => {
                let enter = enter.borrow_mut().take();
                enter.ok_or_else(no_yield)?(ctx)
            }
            Manager::Null(value) => Ok(Entered {
                value: value.clone(),
                exit: Box::new(|_, _| Ok(false)),
            }),
            Manager::Suppress(kinds) => {
                let kinds = kinds.clone();
                Ok(Entered {
                    value: Value::None,
                    exit: Box::new(move |_, thrown| {
                        Ok(thrown.is_some_and(|e| kinds.contains(&&*e.kind)))
                    }),
                })
            }
        },
        Value::ExitStack(stack) => {
            let stack = Rc::clone(stack);
            Ok(Entered {
                value: value.clone(),
                exit: Box::new(move |ctx, thrown| unwind(ctx, &stack, thrown)),
            })
        }
        other => Err(Exc::type_error(format!(
            "'{}' object does not support the context manager protocol",
            other.type_name()
        ))),
    }
}

/// Leave a context manager after its body, which ended as `done`.
pub fn leave(ctx: &Ctx, exit: Exit, done: R<Flow>) -> R<Flow> {
    match done {
        Ok(flow) => exit(ctx, None).map(|_| flow),
        Err(e) => {
            let ends = exit(ctx, Some(e.clone()));
            // What is not implemented is no exception of the program, which
            // neither ends it nor raises another one in its place.
            if &*e.kind != crate::value::NOT_LOWERED && ends? {
                Ok(Flow::Next)
            } else {
                Err(e)
            }
        }
    }
}

/// The managers that `contextlib.ExitStack` has entered.
pub type Stack = Rc<RefCell<Vec<Exit>>>;

/// Leave the managers of a stack, the last one first.
fn unwind(ctx: &Ctx, stack: &Stack, mut thrown: Option<Exc>) -> R<bool> {
    let given = thrown.is_some();
    loop {
        let Some(exit) = stack.borrow_mut().pop() else {
            break;
        };
        let done = thrown.take().map_or(Ok(Flow::Next), Err);
        thrown = leave(ctx, exit, done).err();
    }
    thrown.map_or(Ok(given), Err)
}

/// `stack.enter_context(manager)`.
pub(crate) fn enter_context(ctx: &Ctx, stack: &Stack, args: Args) -> R {
    let mut p = crate::Params::new("enter_context", args);
    let manager = p.required("cm")?;
    p.finish()?;
    let entered = enter(ctx, &manager)?;
    stack.borrow_mut().push(entered.exit);
    Ok(entered.value)
}
