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

/// A context manager that can be entered once.
pub struct Manager(RefCell<Option<Enter>>);

/// A context manager from its `__enter__`.
pub fn manager(enter: impl FnOnce(&Ctx) -> R<Entered> + 'static) -> Value {
    Value::Manager(Rc::new(Manager(RefCell::new(Some(Box::new(enter))))))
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
pub fn generator(run: impl FnOnce(&Ctx) -> R<Suspended> + 'static) -> Value {
    manager(|ctx| {
        let at = run(ctx)?;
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

pub fn no_yield() -> Exc {
    Exc::new("RuntimeError", "generator didn't yield")
}

pub fn second_yield() -> Exc {
    Exc::new("RuntimeError", "generator didn't stop")
}

/// Enter a context manager.
pub fn enter(ctx: &Ctx, value: &Value) -> R<Entered> {
    let Value::Manager(manager) = value else {
        return Err(Exc::type_error(format!(
            "'{}' object does not support the context manager protocol",
            value.type_name()
        )));
    };
    let enter = manager.0.borrow_mut().take().ok_or_else(no_yield)?;
    enter(ctx)
}

/// Leave a context manager after its body, which ended as `done`.
pub fn leave(ctx: &Ctx, exit: Exit, done: R<Flow>) -> R<Flow> {
    match done {
        Ok(flow) => exit(ctx, None).map(|_| flow),
        Err(e) => {
            let ends = exit(ctx, Some(e.clone()))?;
            // What is not implemented is no exception of the program.
            if ends && &*e.kind != "NotLoweredError" {
                Ok(Flow::Next)
            } else {
                Err(e)
            }
        }
    }
}

/// The managers that `contextlib.ExitStack` has entered.
pub type Stack = Rc<RefCell<Vec<Exit>>>;

/// `contextlib.ExitStack()`.
pub fn exit_stack() -> Value {
    manager(|_| {
        let stack = Stack::default();
        Ok(Entered {
            value: Value::ExitStack(Rc::clone(&stack)),
            exit: Box::new(move |ctx, mut thrown| {
                let given = thrown.is_some();
                loop {
                    let Some(exit) = stack.borrow_mut().pop() else {
                        break;
                    };
                    let done = thrown.take().map_or(Ok(Flow::Next), Err);
                    thrown = leave(ctx, exit, done).err();
                }
                match thrown {
                    Some(e) => Err(e),
                    None => Ok(given),
                }
            }),
        })
    })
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
