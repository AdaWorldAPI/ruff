//! Where data comes from.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use crate::call::{Args, Ctx};
use crate::date::{Date, DateTime};
use crate::value::{Env, Exc, R, Records, Value};

/// What the runtime must know of a field before it reads one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldType {
    /// A relation to the named model, to one record or many.
    Relation(String),
    Int,
    Float,
    /// Anything whose empty value is `False`.
    Scalar,
}

/// The data and the parts of the framework a program needs from outside.
pub trait Host {
    fn field_type(&self, model: &str, name: &str) -> Option<FieldType>;

    /// An attribute of a model as the framework has it once the model is loaded,
    /// which comes before what a compiled class says. `None` when the host knows
    /// nothing of it.
    fn model_attr(&self, _model: &str, _name: &str) -> Option<Value> {
        None
    }

    /// What a function that keeps its results gave for this key in another run of
    /// the program, where the host knows that it would give the same now. The key
    /// begins with the name of the model.
    fn remembered(&self, _function: &'static str, _key: &Value) -> R<Option<Value>> {
        Ok(None)
    }

    /// What such a function gave now, for a host that can say so later.
    fn remembers(&self, _function: &'static str, _key: &Value, _value: &Value) -> R<()> {
        Ok(())
    }

    /// The names of `Model._fields`, in the order the framework has them.
    /// `None` from a host that cannot list them.
    fn field_names(&self, _model: &str) -> Option<Rc<[Rc<str>]>> {
        None
    }

    /// `Model._fields[name].attr` (`type`, `comodel_name`, ...).
    fn field_attr(&self, model: &str, name: &str, attr: &str) -> R {
        Err(Exc::not_lowered(format!("{model}.{name}'s field.{attr}")))
    }

    /// The class of `Model._fields[name]`, by its qualified name, when it is one
    /// of the program. What the class has then answers for the field, less what
    /// the field has of its own.
    fn field_class(&self, _model: &str, _name: &str) -> Option<&str> {
        None
    }

    /// An attribute that a field with a class has of its own, `None` for one
    /// that it leaves to the class.
    fn field_own(&self, _ctx: &Ctx, _model: &str, _name: &str, _attr: &str) -> R<Option<Value>> {
        Ok(None)
    }

    /// `Model._fields[name].method(...)`.
    fn field_call(&self, _ctx: &Ctx, model: &str, name: &str, method: &str, _args: Args) -> R {
        Err(Exc::not_lowered(format!(
            "{model}.{name}'s field.{method}()"
        )))
    }

    /// A field of one record.
    fn field(&self, ctx: &Ctx, record: &Records, name: &str) -> R;

    /// `records.name = value`, of one record or more: all of them have the value
    /// before anything looks at one.
    fn set_field(&self, _ctx: &Ctx, record: &Records, name: &str, _value: Value) -> R<()> {
        Err(Exc::not_lowered(format!("writing {}.{name}", record.model)))
    }

    /// `env.name` (`company`, `user`, ...).
    fn env_attr(&self, _env: &Env, name: &str) -> R {
        Err(Exc::not_lowered(format!("env.{name}")))
    }

    /// The current day: of the clock, or for an environment as its user's time
    /// zone has it.
    fn today(&self, _env: Option<&Env>) -> R<Date> {
        Err(Exc::not_lowered("the current day"))
    }

    /// The current time without its zone: of the clock, or as it is in `zone`,
    /// which is what [`Host::env_attr`] gives as an environment's `tz`.
    fn now(&self, _zone: Option<&Value>) -> R<DateTime> {
        Err(Exc::not_lowered("the current time"))
    }

    /// A method neither compiled nor a recordset primitive.
    fn call(&self, _ctx: &Ctx, records: &Records, name: &str, _args: Args) -> R {
        Err(Exc::not_lowered(format!("{}.{name}()", records.model)))
    }

    /// Whether a part of the application is installed, whose methods run only
    /// then. A host that does not tell them apart has all of them.
    fn installed(&self, _part: &str) -> R<bool> {
        Ok(true)
    }

    /// The identifier of a record that is none of the database, which
    /// `records.browse([False])` is one of: as false as 0, unless the host has
    /// such records and reads their fields.
    fn placeholder(&self, _ctx: &Ctx, _records: &Records) -> R<i64> {
        Ok(0)
    }

    /// The `id` of a record that is not stored, where the host has an object for
    /// it, as Odoo's `NewId`. `None` for the number itself.
    fn new_id(&self, _ctx: &Ctx, _model: &str, _id: i64) -> R<Option<Value>> {
        Ok(None)
    }

    /// The number of the record of `model` that such an object is the `id` of,
    /// also of one that nobody has asked for yet.
    fn number_of(&self, _model: &str, _id: &Value) -> Option<i64> {
        None
    }

    /// The stored record that this one is, or that it stands for.
    fn origin(&self, _model: &str, id: i64) -> Option<i64> {
        Some(id)
    }

    /// Whether the class of `model` is or derives from that of `of`, which
    /// `isinstance(records, registry[of])` asks.
    fn model_derives(&self, model: &str, of: &str) -> R<bool> {
        if model == of {
            return Ok(true);
        }
        Err(Exc::not_lowered(format!(
            "whether {model} derives from {of}"
        )))
    }

    /// `model in env`: whether there is such a model.
    fn has_model(&self, model: &str) -> R<bool> {
        Err(Exc::not_lowered(format!("whether {model} is a model")))
    }

    /// `odoo.tools.config[name]`: an option that the server was started with.
    fn option(&self, name: &str) -> R {
        Err(Exc::not_lowered(format!("the option {name} of the server")))
    }

    /// The language of the user, for a text that nothing else says it of. `None`
    /// is English.
    fn language(&self) -> R<Option<Rc<str>>> {
        Ok(None)
    }

    /// A term of the source of `module` in another language, `None` where there
    /// is no translation.
    fn translation(&self, _module: &str, language: &str, _term: &str) -> R<Option<Rc<str>>> {
        Err(Exc::not_lowered(format!("texts in {language}")))
    }

    /// A function that the config leaves to the host, by qualified name.
    fn function(&self, _ctx: &Ctx, name: &str, _args: Args) -> R {
        Err(Exc::not_lowered(format!("{name}()")))
    }

    /// `super().name(...)` in a compiled method that overrides the host's own.
    fn call_super(&self, _ctx: &Ctx, records: &Records, name: &str, _args: Args) -> R {
        Err(Exc::not_lowered(format!(
            "super().{name}() of {}",
            records.model
        )))
    }
}

/// Records held in memory.
#[derive(Debug, Default)]
pub struct MemoryHost {
    pub types: BTreeMap<(String, String), FieldType>,
    pub rows: RefCell<BTreeMap<(String, i64), BTreeMap<String, Value>>>,
    pub env: BTreeMap<String, Value>,
    /// The parts of the application that are not installed.
    pub absent: Vec<String>,
    pub today: Option<Date>,
    pub now: Option<DateTime>,
}

impl MemoryHost {
    pub fn define(&mut self, model: &str, field: &str, kind: FieldType) {
        self.types.insert((model.into(), field.into()), kind);
    }

    pub fn put(&self, model: &str, id: i64, field: &str, value: Value) {
        self.rows
            .borrow_mut()
            .entry((model.into(), id))
            .or_default()
            .insert(field.into(), value);
    }
}

impl Host for MemoryHost {
    fn field_type(&self, model: &str, name: &str) -> Option<FieldType> {
        self.types.get(&(model.into(), name.into())).cloned()
    }

    fn field(&self, _ctx: &Ctx, record: &Records, name: &str) -> R {
        let id = record.ids.first().copied().unwrap_or(0);
        self.rows
            .borrow()
            .get(&(record.model.to_string(), id))
            .and_then(|row| row.get(name))
            .cloned()
            .map(|v| match v {
                // A relation is read in the environment of its record.
                Value::Records(r) => {
                    Value::records(&r.model, r.ids.to_vec(), std::rc::Rc::clone(&record.env))
                }
                v => v,
            })
            .ok_or_else(|| Exc::not_lowered(format!("{}({id}).{name} is not loaded", record.model)))
    }

    fn set_field(&self, _ctx: &Ctx, record: &Records, name: &str, value: Value) -> R<()> {
        for id in record.ids.iter() {
            self.put(&record.model, *id, name, value.clone());
        }
        Ok(())
    }

    fn installed(&self, part: &str) -> R<bool> {
        Ok(!self.absent.iter().any(|absent| absent == part))
    }

    fn env_attr(&self, _env: &Env, name: &str) -> R {
        self.env
            .get(name)
            .cloned()
            .ok_or_else(|| Exc::not_lowered(format!("env.{name}")))
    }

    fn now(&self, _zone: Option<&Value>) -> R<DateTime> {
        let now = self.now.clone();
        now.ok_or_else(|| Exc::not_lowered("the current time"))
    }

    fn today(&self, _env: Option<&Env>) -> R<Date> {
        self.today
            .ok_or_else(|| Exc::not_lowered("the current day"))
    }
}
