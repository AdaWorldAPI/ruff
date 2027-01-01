//! What a slice of models compiles to: overriding, `super()`, dispatch, the
//! boundary and the residuals. Two small modules stand for a framework's base
//! module and an extension of it.

use std::collections::BTreeSet;
use std::path::Path;
use std::rc::Rc;

use ruff_python_lower::config::Config;
use ruff_python_lower::{compile, emit, overrides, report};
use ruff_python_polyfill as rt;

#[path = "data/models.generated.rs"]
mod generated;

const BASE: &str = r#"
from odoo import api, models
from contextlib import contextmanager
from app.errors import AccessError
from app.tools import remembered, whenever

def widened(self, by=1):
    return self.width + by

class Token:
    def __init__(self, shape, fails=False):
        self.shape = shape
        self.fails = fails

    def __hash__(self):
        if self.fails:
            raise ValueError('no hash')
        return self.shape.sized('hash')

    def __eq__(self, other):
        if other.fails is None:
            raise TypeError('no comparison')
        return self.shape.sized('eq') == other.shape.sized('eq')

class Shape(models.Model):
    _name = 'shape'

    @remembered("what + \"\"", 'self' '.id')
    def sized(self, what):
        return self.width

    @remembered('token')
    def by_token(self, token):
        return token.shape.width

    def tokens(self):
        first = self.by_token(Token(self))
        self.width = first + 1
        found = [first, self.by_token(Token(self))]
        try:
            self.by_token(Token(self, True))
        except ValueError as e:
            found.append(str(e))
        self.width = 50
        found.append(self.by_token(Token(self, None)))
        return found + [self.nested('n'), self.nested('n')]

    @remembered('what')
    def nested(self, what):
        if self.width < 100:
            self.width = 100
            self.nested(what)
            return 'last'
        return 'first'

    @api.model
    def total(self, shapes):
        return sum(shape.area() for shape in shapes)

    @whenever('xml' not in modes, remembered('tuple(self.ids)', 'by', cache='sizes'))
    def measured(self, by=1):
        if by is None:
            return self.missing
        return sum(shape.width for shape in self) * by

    # A function of the module, and with a record its method.
    wide = widened

    def widths(self):
        return [shape.wide(2) for shape in self] + [shape.wide() for shape in self]

    @staticmethod
    def times(of, by=2):
        return of * by

    @classmethod
    def doubled(cls, of):
        return cls.times(of) + cls.halved(0)

    @classmethod
    def halved(cls, of):
        return of // 2

    @classmethod
    def named(cls):
        return cls._name

    def denied(self):
        raise OSError(13, 'denied')

    def refused(self):
        return PermissionError(*self.ids)

    @classmethod
    def of_records(cls):
        return cls.area()

    @property
    def callback(self):
        return self.area

    @classmethod
    def of_a_property(cls):
        return cls.callback()

    def of_the_class(self):
        return [self.doubled(3), self.halved(9)]

    def statics(self):
        mapped = list(map(Shape.times, [1, 2]))
        return [Shape.times(3), Shape.times(by=4, of=1), self.times(5), self.times(5, by=3), mapped]

    def area(self):
        return self.width * self.height

    def unlink(self, reason):
        return super().unlink(reason) + 1

    @api.model_create_multi
    def create(self, vals_list):
        return [vals['name'] for vals in vals_list]

    def names(self):
        def each():
            for shape in self:
                yield shape.name
        return list(each())

class Circle(models.Model):
    _name = 'circle'

    def area(self):
        return self.radius ** 2

    def outside(self):
        self.recompute_everything()
        return self.env['shape'].total(self)

    def locked(self):
        global LOCKED
        LOCKED = self

    @unheard_of
    def decorated(self):
        return 1

    @remembered('self.id')
    def kept(self):
        return 1

    def unknown(self):
        return mystery(1)

    @contextmanager
    def watched(self):
        before = self.radius
        yield
        self.changed = self.radius != before

    @contextmanager
    def each(self):
        for circle in self:
            yield

    def refused(self):
        try:
            self.width
        except AccessError:
            raise

    @whenever(True, remembered('self.id'))
    def chosen(self):
        return 1

    @whenever(True, property)
    def sometimes_read(self):
        return 1

    @whenever(*(), remembered('self.id'))
    def spread(self):
        return 1

    @whenever(remembered('self.id'))
    def alone(self):
        return 1
"#;

const EXTENSION: &str = r"
from odoo import models
from app.tools import remembered

class Shape(models.Model):
    _inherit = 'shape'

    def area(self):
        return super().area() + 1

    @staticmethod
    def times(of, by=2):
        return -of * by

    @remembered('tuple(self.ids)', 'by')
    def measured(self, by=1):
        return [super().measured(by), by]
";

fn config(roots: &[&str], extra: &str) -> Config {
    toml::from_str(&format!(
        "namespace = 'demo'\nsource_env = 'X'\nsource_revision = 'r'\noutput = '.'\nharvest = '.'\n\
         [slice]\nroots = {roots:?}\nmodules = [{{ name = 'base', path = 'base.py' }}, {{ name = 'ext', path = 'ext.py' }}]\n{extra}"
    ))
    .unwrap()
}

/// What `models.generated.rs` is compiled from.
fn running() -> Config {
    let roots = &[
        "shape.total",
        "shape.area",
        "shape.unlink",
        "shape.create",
        "shape.widths",
        "shape.statics",
        "shape.of_the_class",
        "shape.measured",
        "shape.tokens",
    ];
    config(
        roots,
        "parts = ''\nclasses = ['base']\n[boundary]\ncalls = ['unlink']\ninstead = { unlink = 'the host deletes' }\n\
         [decorators]\n'app.tools.remembered' = 'kept'\n'app.tools.whenever' = 'conditional'\n",
    )
}

/// The generated Rust, the rows of the store and the slag, as text.
fn run(config: &Config) -> (String, BTreeSet<String>, Vec<String>) {
    let read = |p: &str| Ok(if p == "base.py" { BASE } else { EXTENSION }.to_owned());
    let compiled = compile(config, &read).unwrap();
    let rows = report::files(config, &compiled)["demo.rows.tsv"]
        .lines()
        .map(|l| l.split('\t').take(3).collect::<Vec<_>>().join(" "))
        .collect();
    let slag = report::report(config, &compiled)
        .slag
        .iter()
        .flat_map(|s| s.items.iter().map(move |i| format!("{}: {i}", s.reason)))
        .collect();
    (emit::lib_rs(config, &compiled), rows, slag)
}

/// The generated crate, compiled and run. `LOWER_BLESS=1` rewrites it.
#[test]
fn the_generated_methods_run() {
    let (code, _, _) = run(&running());
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/models.generated.rs");
    if std::env::var_os("LOWER_BLESS").is_some() {
        std::fs::write(&path, &code).unwrap();
    }
    assert!(
        code == std::fs::read_to_string(&path).unwrap(),
        "run with LOWER_BLESS=1 and review the diff"
    );

    // Where the extension is not installed, what it puts on top of the base's
    // methods does not run.
    let mut without = rt::MemoryHost::default();
    without.absent.push("ext".into());
    for (id, side) in [(1, 3), (2, 5)] {
        for field in ["width", "height"] {
            without.define("shape", field, rt::FieldType::Int);
            without.put("shape", id, field, rt::Value::Int(side));
        }
    }
    let ctx = rt::Ctx::new(Rc::new(without), generated::METHODS, 12)
        .with_classes(generated::CLASSES)
        .with_names(generated::NAMES);
    let shapes = rt::Value::records("shape", vec![1, 2], Rc::default());
    let none = rt::Value::records("shape", Vec::new(), Rc::default());
    let total = rt::ops::call_method(&ctx, &none, "total", rt::Args::new().pos(shapes.clone()));
    let total = total.unwrap();
    assert!(total.py_eq(&rt::Value::Int(9 + 25)), "{total:?}");
    let by = rt::Args::new().kw("by", rt::Value::Int(1));
    let measured = rt::ops::call_method(&ctx, &shapes, "measured", by).unwrap();
    assert_eq!(rt::format::repr(&measured), "8");

    let mut host = rt::MemoryHost::default();
    for field in ["width", "height"] {
        host.define("shape", field, rt::FieldType::Int);
        host.put("shape", 1, field, rt::Value::Int(3));
        host.put("shape", 2, field, rt::Value::Int(5));
    }
    host.define("circle", "radius", rt::FieldType::Int);
    host.put("circle", 1, "radius", rt::Value::Int(2));
    let ctx = rt::Ctx::new(Rc::new(host), generated::METHODS, 12)
        .with_classes(generated::CLASSES)
        .with_names(generated::NAMES);
    let records = |model, ids| rt::Value::records(model, ids, Rc::default());
    let total = |of| {
        let args = rt::Args::new().pos(of);
        rt::ops::call_method(&ctx, &records("shape", Vec::new()), "total", args)
    };
    // The extension adds one to each area.
    let shapes = total(records("shape", vec![1, 2])).unwrap();
    assert!(shapes.py_eq(&rt::Value::Int(9 + 1 + 25 + 1)), "{shapes:?}");
    let two = records("shape", vec![1, 2]);
    let widths = rt::ops::call_method(&ctx, &two, "widths", rt::Args::new()).unwrap();
    assert_eq!(rt::format::repr(&widths), "[5, 7, 4, 6]");
    // A method of the class, which another one calls on it.
    let of_the_class = rt::ops::call_method(&ctx, &two, "of_the_class", rt::Args::new());
    assert_eq!(rt::format::repr(&of_the_class.unwrap()), "[-6, 4]");
    // The class has its own, a record the one that overrides it.
    let statics = rt::ops::call_method(&ctx, &two, "statics", rt::Args::new()).unwrap();
    assert_eq!(rt::format::repr(&statics), "[6, 4, -10, -15, [2, 4]]");
    // What is kept is the same for the same key until it is forgotten, and what
    // the overridden method gives is another thing.
    let measured = |ids: Vec<i64>, by| {
        let args = rt::Args::new().kw("by", by);
        rt::ops::call_method(&ctx, &records("shape", ids), "measured", args)
            .map(|v| rt::format::repr(&v))
    };
    let one = rt::Value::Int(1);
    assert_eq!(measured(vec![1, 2], one.clone()), Ok("[8, 1]".into()));
    let first = records("shape", vec![1]);
    rt::ops::setitem(&ctx, &first, rt::Value::str("width"), rt::Value::Int(4)).unwrap();
    assert_eq!(measured(vec![1, 2], one.clone()), Ok("[8, 1]".into()));
    assert_eq!(
        measured(vec![1, 2], rt::Value::Int(2)),
        Ok("[18, 2]".into())
    );
    assert_eq!(measured(vec![1], one.clone()), Ok("[4, 1]".into()));
    // An error is not kept, and what cannot be a key is no error of its own.
    assert_eq!(
        &*measured(vec![1], rt::Value::None).unwrap_err().kind,
        "AttributeError"
    );
    let listed = rt::Value::list(vec![one.clone()]);
    assert_eq!(measured(vec![1], listed), Ok("[[1, 1, 1, 1], [1]]".into()));
    ctx.forget();
    assert_eq!(measured(vec![1, 2], one), Ok("[9, 1]".into()));
    rt::ops::setitem(&ctx, &first, rt::Value::str("width"), rt::Value::Int(3)).unwrap();
    // Hashing and comparing a key keep results themselves, and what they raise
    // is raised.
    ctx.forget();
    let tokens = rt::ops::call_method(&ctx, &first, "tokens", rt::Args::new()).unwrap();
    assert_eq!(
        rt::format::repr(&tokens),
        "[3, 3, 'no hash', 50, 'last', 'last']"
    );
    rt::ops::setitem(&ctx, &first, rt::Value::str("width"), rt::Value::Int(3)).unwrap();
    let circles = total(records("circle", vec![1])).unwrap();
    assert!(circles.py_eq(&rt::Value::Int(4)), "{circles:?}");
}

#[test]
fn records_answer_as_in_odoo() {
    let mut host = rt::MemoryHost::default();
    host.define("res.company", "name", rt::FieldType::Scalar);
    let ctx = rt::Ctx::new(Rc::new(host), &[], 12);
    let call = |value: &rt::Value, name, args| rt::ops::call_method(&ctx, value, name, args);
    let env = |value: &rt::Value| match value {
        rt::Value::Records(r) => (*r.env).clone(),
        other => panic!("{other:?}"),
    };
    let args = || rt::Args::new();
    let records = |ids| rt::Value::records("res.company", ids, Rc::default());

    let two = records(vec![1, 2]);
    let ids = call(&two, "mapped", args().pos(rt::Value::str("id"))).unwrap();
    assert_eq!(rt::format::repr(&ids), "[1, 2]");

    // A context given in place of the current one keeps the companies.
    let one = call(
        &two,
        "with_context",
        args().kw("allowed_company_ids", ids.clone()),
    )
    .unwrap();
    let other = rt::Value::dict(rt::Dict::default());
    let kept = env(&call(&one, "with_context", args().pos(other)).unwrap()).context;
    let companies = rt::Value::str("allowed_company_ids");
    assert!(kept.get(&companies).is_some_and(|v| v.py_eq(&ids)));
    let own = args().kw("allowed_company_ids", rt::Value::None);
    let own = env(&call(&one, "with_context", own).unwrap()).context;
    assert!(own.get(&companies).is_some_and(rt::Value::is_none));

    let company = |of| call(&two, "with_company", args().pos(of)).map(|r| env(&r).company);
    assert_eq!(company(rt::Value::Int(0)), Ok(None));
    assert_eq!(company(rt::Value::Int(3)), Ok(Some(3)));
    assert_eq!(company(records(vec![4])), Ok(Some(4)));
    assert_eq!(company(records(Vec::new())), Ok(None));
    assert_eq!(&*company(two.clone()).unwrap_err().kind, "ValueError");
}

/// What a decorator of the application does shows in no call, says the config.
#[test]
fn a_decorator_is_transparent_by_the_config() {
    let slag = |kind: &str| {
        let own = format!("[decorators]\n'app.tools.remembered' = '{kind}'");
        run(&config(&["circle.kept"], &own)).2
    };
    assert_eq!(slag("transparent"), [""; 0]);
    assert_eq!(slag("kept"), [""; 0]);
    // A property is none of a model that is called.
    assert_eq!(slag("property").len(), 1);
    assert_eq!(run(&config(&["circle.kept"], "")).2.len(), 1);
}

/// One that applies another may apply one that keeps results. How a class binds a method
/// is not read from it, and neither is a call of which it is open what it is given.
#[test]
fn a_conditional_decorator_stands_for_one_that_keeps() {
    let own = "[decorators]\n'app.tools.remembered' = 'kept'\n'app.tools.whenever' = 'conditional'";
    let run = |of: &str| run(&config(&[of], own));
    let (code, _, slag) = run("circle.chosen");
    assert_eq!(slag, [""; 0]);
    assert!(code.contains("ctx.remember("), "{code}");
    for of in ["circle.sometimes_read", "circle.spread", "circle.alone"] {
        let slag = run(of).2;
        assert_eq!(slag.len(), 1, "{of}: {slag:?}");
        assert!(slag[0].contains("app.tools.whenever"), "{slag:?}");
    }
}

#[test]
fn an_extension_overrides_and_super_reaches_what_it_overrides() {
    let (code, rows, slag) = run(&config(&["shape.area"], ""));
    assert!(slag.is_empty(), "{slag:?}");
    // The table answers with the extension; the base keeps its own function.
    assert!(code.contains("rt::Method { model: \"shape\", name: \"area\", f: shape__area }"));
    assert!(code.contains("self::shape__area__0(ctx, rt::Args::new().pos("));
    assert!(
        rows.contains("CALLS_RESOLVED demo::shape::area demo::base::shape::area"),
        "{rows:?}"
    );
}

#[test]
fn one_record_is_created_as_several_are() {
    let ctx = rt::Ctx::new(Rc::new(Unlinks), generated::METHODS, 12).with_names(generated::NAMES);
    let none = rt::Value::records("shape", Vec::new(), Rc::default());
    let values = |name: &str| {
        let mut values = rt::Dict::default();
        values
            .insert(rt::Value::str("name"), rt::Value::str(name))
            .unwrap();
        rt::Value::dict(values)
    };
    let create = |args| {
        let made = rt::ops::call_method(&ctx, &none, "create", args).unwrap();
        rt::format::repr(&made)
    };
    let args = rt::Args::new;
    assert_eq!(create(args().pos(values("a"))), "['a']");
    assert_eq!(create(args().kw("vals_list", values("a"))), "['a']");
    let context = args()
        .kw("context", values("b"))
        .kw("vals_list", values("a"));
    let context = rt::call::create_multi(context);
    assert_eq!(rt::format::repr(&context.kw[0].1), "{'name': 'b'}");
    assert_eq!(rt::format::repr(&context.kw[1].1), "[{'name': 'a'}]");
    let both = rt::Value::list(vec![values("a"), values("b")]);
    assert_eq!(create(args().pos(both)), "['a', 'b']");
}

/// A host whose own `unlink` counts the records.
struct Unlinks;

impl rt::Host for Unlinks {
    fn field_type(&self, _: &str, _: &str) -> Option<rt::FieldType> {
        None
    }

    fn field(&self, _: &rt::Ctx, _: &rt::Records, name: &str) -> rt::R {
        Err(rt::Exc::not_lowered(name))
    }

    fn call_super(&self, _: &rt::Ctx, r: &rt::Records, name: &str, args: rt::Args) -> rt::R {
        assert_eq!((name, args.pos.len()), ("unlink", 1));
        Ok(rt::Value::Int(i64::try_from(r.ids.len()).unwrap()))
    }
}

#[test]
fn super_of_the_earliest_definition_is_the_hosts() {
    // Without a boundary there is no host to ask.
    let (_, _, slag) = run(&config(&["shape.unlink"], ""));
    assert_eq!(slag.len(), 1, "{slag:?}");
    assert!(slag[0].starts_with("super_leaves_the_slice"), "{slag:?}");

    let (_, rows, slag) = run(&running());
    assert!(slag.is_empty(), "{slag:?}");
    assert!(
        rows.contains("UNRESOLVED_CALL demo::shape::unlink dynamic"),
        "{rows:?}"
    );
    let ctx = rt::Ctx::new(Rc::new(Unlinks), generated::METHODS, 12).with_names(generated::NAMES);
    let two = rt::Value::records("shape", vec![1, 2], Rc::default());
    let args = rt::Args::new().pos(rt::Value::str("why"));
    let done = rt::ops::call_method(&ctx, &two, "unlink", args).unwrap();
    assert!(done.py_eq(&rt::Value::Int(3)), "{done:?}");
}

#[test]
fn super_may_name_its_own_class() {
    let slag = |arguments: &str| {
        let config = config(&["shape.area"], "");
        let text = EXTENSION.replace("super()", &format!("super({arguments})"));
        let read = |p: &str| Ok(if p == "base.py" { BASE } else { &text }.to_owned());
        let compiled = compile(&config, &read).unwrap();
        let code = emit::lib_rs(&config, &compiled);
        let resolved = code.contains("self::shape__area__0(ctx, rt::Args::new().pos(");
        let checked = code.contains("rt::call::of_model(");
        assert_eq!(checked, resolved && !arguments.is_empty(), "{code}");
        let slag = report::report(&config, &compiled).not_lowered;
        assert_eq!(resolved, slag == 0, "{arguments}");
        slag
    };
    assert_eq!(slag(""), 0);
    assert_eq!(slag("Shape, self"), 0);
    // Another class begins the search elsewhere.
    assert_eq!(slag("Circle, self"), 1);
    assert_eq!(slag("Shape, self[0]"), 0);
    // Nor is a local variable the class whose name it has.
    let text = EXTENSION.replace(
        "return super()",
        "Shape = None\n        return super(Shape, self)",
    );
    let read = |p: &str| Ok(if p == "base.py" { BASE } else { &text }.to_owned());
    let config = config(&["shape.area"], "");
    let compiled = compile(&config, &read).unwrap();
    assert_eq!(report::report(&config, &compiled).not_lowered, 1);
}

const MIXED: &str = "
class Mixin(Model):
    _name = 'mixin'
    def unlink(self):
        return super().unlink()
    def _own(self):
        return self._kind()
    def _kind(self):
        return 'mixin'
class Second(Model):
    _name = 'second'
    def unlink(self):
        return super().unlink()
class Between(Model):
    _name = 'between'
    _inherit = ['mixin']
class Shape(Model):
    _name = 'shape'
    _inherit = INHERIT
    def unlink(self):
        return super().unlink()
    def _kind(self):
        return 'shape'
    def ask(self):
        return self._own()
";

/// The Rust of a slice where `shape` inherits as given, and the slag.
fn mixed(inherit: &str, roots: &[&str], boundary: &str) -> (String, Vec<String>) {
    let config = config(roots, boundary);
    let text = MIXED.replace("INHERIT", inherit);
    let read = |p: &str| Ok(if p == "base.py" { text.as_str() } else { "" }.to_owned());
    let compiled = compile(&config, &read).unwrap();
    let slag = report::report(&config, &compiled).slag;
    let slag = slag.into_iter().flat_map(|s| s.items).collect();
    (emit::lib_rs(&config, &compiled), slag)
}

/// What a mixin of the slice defines comes before the host's.
#[test]
fn super_follows_the_order_of_inheritance() {
    const BASE: &str = "[boundary]\nbase = ['unlink']";
    let next = |inherit: &str| {
        let (code, slag) = mixed(inherit, &["shape.unlink"], BASE);
        let body = code.split("fn shape__unlink(").nth(1).unwrap();
        let body = &body[..body.find("\n}").unwrap()];
        let next = [
            "self::mixin__unlink(",
            "self::second__unlink(",
            "call_super(",
        ];
        let next: Vec<&str> = next.into_iter().filter(|n| body.contains(n)).collect();
        (next.join(" "), slag.len())
    };
    assert_eq!(next("['shape', 'other']"), ("call_super(".into(), 0));
    assert_eq!(
        next("('other', 'mixin')"),
        ("self::mixin__unlink(".into(), 0)
    );
    assert_eq!(next("'between'"), ("self::mixin__unlink(".into(), 0));
    // The next one after the mixin is another for the shape than for the mixin
    // alone: the model of the records says which.
    assert_eq!(
        next("['mixin', 'second']"),
        ("self::mixin__unlink(".into(), 0)
    );
    let (code, _) = mixed("['mixin', 'second']", &["shape.unlink"], BASE);
    let body = code.split("fn mixin__unlink(").nth(1).unwrap();
    let body: String = body[..body.find("\n}").unwrap()]
        .split_whitespace()
        .collect();
    let by_model = concat!(
        r#"match&*rt::call::model_of(&this)?{"#,
        r#""between"|"mixin"=>rt::ops::call_super(ctx,&this.clone(),"unlink",rt::Args::new())?,"#,
        r#""shape"=>self::second__unlink(ctx,rt::Args::new().pos(this.clone()))?,"#,
        r#"_=>returnErr(rt::Exc::not_lowered("super().unlinkofmixin")),"#
    );
    assert!(body.contains(by_model), "{body}");
    // Python has no order for these.
    assert_eq!(next("['mixin', 'between']"), (String::new(), 1));
    // What nobody can read may be anything.
    assert_eq!(next("names()").0, "");
    assert_eq!(next("['mixin', 'shape']").0, "");

    // Without a base there is no host to ask, and it can stand for one model.
    let (_, slag) = mixed("'mixin'", &["shape.unlink"], "");
    assert!(
        slag.len() == 1 && slag[0].starts_with("mixin.unlink"),
        "{slag:?}"
    );
    let cut = "[boundary]\ncalls = ['mixin.unlink']\ninstead = { 'mixin.unlink' = 'x' }";
    let (code, slag) = mixed("'mixin'", &["shape.unlink"], cut);
    assert!(slag.is_empty(), "{slag:?}");
    assert!(code.contains("call_super(") && !code.contains("fn mixin__unlink("));
}

/// A mixin that an extension names before the model stands between its definitions, which
/// is told apart from one below them only by what has the same name.
#[test]
fn a_mixin_comes_between_the_definitions_of_a_model() {
    const BASE: &str = "[boundary]\nbase = ['unlink']";
    let slag = |mixin: &str, extension: &str| {
        let config = config(&["shape.unlink", "shape.ask"], BASE);
        let text = format!(
            "
class Mixin(Model):
    _name = 'mixin'
    _description = 'A mixin'
    def _own(self):
        return 'mixin'
{mixin}
class Shape(Model):
    _name = 'shape'
    _description = 'A shape'
    def unlink(self):
        return super().unlink()
    def ask(self):
        return self._own()
class More(Model):
    _name = 'shape'
    _inherit = ['mixin', 'shape']
{extension}
"
        );
        let read = |p: &str| Ok(if p == "base.py" { text.as_str() } else { "" }.to_owned());
        let compiled = compile(&config, &read).unwrap();
        let slag = report::report(&config, &compiled).slag;
        (emit::lib_rs(&config, &compiled), slag.len())
    };
    let (code, none) = slag("", "    def more(self):\n        return 1");
    assert_eq!(none, 0);
    assert!(code.contains(r#"rt::Method { model: "shape", name: "_own", f: mixin___own }"#));
    // The extension comes before the mixin in any case.
    let own = "    def _own(self):\n        return super()._own()";
    assert_eq!(slag("", own).1, 0);
    // One that the shape has as well would be between.
    let unlink = "    def unlink(self):\n        return super().unlink()";
    assert_ne!(slag(unlink, "    def more(self):\n        return 1").1, 0);
    // And so would be an attribute that has the name of a method.
    let attribute = "    ask = 1";
    assert_ne!(
        slag(attribute, "    def more(self):\n        return 1").1,
        0
    );
}

#[test]
fn a_model_has_the_methods_it_inherits() {
    let (code, slag) = mixed("'between'", &["shape.ask"], "");
    assert!(slag.is_empty(), "{slag:?}");
    for (model, name, ident) in [
        ("between", "_kind", "mixin___kind"),
        ("between", "_own", "mixin___own"),
        ("mixin", "_kind", "mixin___kind"),
        ("shape", "_kind", "shape___kind"),
        ("shape", "_own", "mixin___own"),
    ] {
        let row = format!("rt::Method {{ model: {model:?}, name: {name:?}, f: {ident} }}");
        assert_eq!(code.matches(&row).count(), 1, "{row}");
    }
}

/// The boundary can cut off one model's definition alone.
#[test]
fn the_boundary_cuts_one_model() {
    let cut = "[boundary]\ncalls = ['circle.area']\ninstead = { 'circle.area' = 'measured' }";
    let (code, rows, slag) = run(&config(&["shape.total"], cut));
    assert!(slag.is_empty(), "{slag:?}");
    assert!(code.contains("fn shape__area(") && !code.contains("fn circle__area("));
    for row in [
        "MAY_DISPATCH demo::shape::total demo::any::area",
        "UNRESOLVED_CALL demo::shape::total dynamic",
        "IMPLEMENTS demo::shape::area demo::any::area",
    ] {
        assert!(rows.contains(row), "{row}: {rows:?}");
    }
    assert!(!rows.contains("IMPLEMENTS demo::circle::area demo::any::area"));
    // Nothing is left to compile, and the call is declared all the same.
    let cut = "[boundary]\ncalls = ['circle.area', 'shape.area']\n\
               instead = { 'circle.area' = 'measured', 'shape.area' = 'measured' }";
    let (_, rows, slag) = run(&config(&["shape.total"], cut));
    assert!(slag.is_empty(), "{slag:?}");
    assert!(rows.contains("UNRESOLVED_CALL demo::shape::total dynamic"));

    // The ledger names the model of such a call as well.
    let config = self::config(&["shape.total"], cut);
    let read = |p: &str| Ok(if p == "base.py" { BASE } else { EXTENSION }.to_owned());
    let files = report::files(&config, &compile(&config, &read).unwrap());
    let ledger = &files["demo.boundary.tsv"];
    for name in ["circle.area", "shape.area"] {
        let row = |l: &&str| l.starts_with(&format!("{name}\tINSTEAD\t1\t"));
        assert!(ledger.lines().any(|l| row(&l)), "{ledger}");
        let facts = &files["demo.boundary.spo.ndjson"];
        assert!(facts.contains(&format!("demo:{name}")), "{facts}");
    }
    assert_eq!(ledger.lines().count(), 4, "{ledger}");

    let read = |p: &str| Ok(if p == "base.py" { BASE } else { EXTENSION }.to_owned());
    for (boundary, why) in [
        (
            "calls = ['circle.area']",
            "cuts circle.area without a reason",
        ),
        ("calls = ['a.b']\ninstead = { 'a.b' = 'x' }", "names a.b"),
        ("calls = ['exists']\nbase = ['exists']", "exists is both"),
    ] {
        let config = self::config(&["shape.total"], &format!("[boundary]\n{boundary}"));
        let error = compile(&config, &read).err().unwrap().to_string();
        assert!(error.contains(why), "{error}");
    }
}

#[test]
fn definitions_of_one_module_keep_apart() {
    const TWO: &str = "
class A(Model):
    _name = 'm'
    def f(self):
        return 0
    def f(self):
        return 1
class B(Model):
    _inherit = 'm'
    def f(self):
        return super().f() + 1
class C(Model):
    _inherit = 'm'
    def f(self):
        return super().f() + 1
";
    let config = config(&["m.f"], "");
    let read = |p: &str| Ok(if p == "base.py" { TWO } else { "" }.to_owned());
    let compiled = compile(&config, &read).unwrap();
    let rows = &report::files(&config, &compiled)["demo.rows.tsv"];
    for edge in [
        "CALLS_RESOLVED\tdemo::m::f\tdemo::base::m::f::1\t",
        "CALLS_RESOLVED\tdemo::base::m::f::1\tdemo::base::m::f::0\t",
    ] {
        assert!(rows.contains(edge), "no {edge} in {rows}");
    }
    // The first `f` of class A is gone, as in Python.
    let code = emit::lib_rs(&config, &compiled);
    assert!(!code.contains("Ok(rt::Value::Int(0))"), "{code}");
}

/// `super()` of another method begins at the same place.
#[test]
fn super_reaches_another_method() {
    const THREE: &str = "
class A(Model):
    _name = 'm'
    def f(self):
        return 1
    @property
    def p(self):
        return 1
class B(Model):
    _inherit = 'm'
    def f(self):
        return 2
    def g(self):
        return super().f()
    def h(self):
        return super().write()
    def q(self):
        return super().p()
class C(Model):
    _inherit = 'm'
    def f(self):
        return 3
";
    let read = |p: &str| Ok(if p == "base.py" { THREE } else { "" }.to_owned());
    let run = |root: &str| {
        let config = config(&[root], "[boundary]\nbase = ['write']");
        let compiled = compile(&config, &read).unwrap();
        let rows = report::files(&config, &compiled)["demo.rows.tsv"].clone();
        (rows, report::report(&config, &compiled).not_lowered)
    };
    let (rows, slag) = run("m.g");
    assert_eq!(slag, 0);
    let edge = "CALLS_RESOLVED\tdemo::m::g\tdemo::base::m::f::0\t";
    assert!(rows.contains(edge), "{rows}");
    let (rows, slag) = run("m.h");
    assert_eq!(slag, 0);
    assert!(rows.contains("demo::m::h\t"), "{rows}");
    assert_eq!(run("m.q").1, 1);
}

#[test]
fn two_units_of_one_name_are_an_error() {
    let config = config(&["base.compute", "base.other"], "");
    let read = |p: &str| {
        let text = "class A(Model):\n    _name = 'base'\n    def compute(self):\n        return 1\ndef compute():\n    return 2\ndef other():\n    return compute()\n";
        Ok(if p == "base.py" { text } else { "" }.to_owned())
    };
    let error = compile(&config, &read).err().unwrap().to_string();
    assert!(error.contains("base__compute"), "{error}");
}

#[test]
fn a_package_imports_from_itself() {
    let mut config = config(&["base.f"], "");
    config.slice.modules[0].path = "base/__init__.py".into();
    config.slice.modules[1].name = "base.ext".into();
    let read = |p: &str| {
        Ok(if p == "ext.py" {
            "def g():\n    return 1\n"
        } else {
            "from .ext import g\ndef f():\n    return g()\n"
        }
        .to_owned())
    };
    let compiled = compile(&config, &read).unwrap();
    assert_eq!(report::report(&config, &compiled).not_lowered, 0);
}

#[test]
fn an_expression_of_a_module_binds_no_name() {
    let slag = |statement: &str| {
        let text = format!(
            "KNOWN = []\ndef g(x):\n    KNOWN.append(x)\n{statement}\ndef f():\n    return KNOWN\n"
        );
        let config = config(&["base.f"], "");
        let read = |p: &str| {
            Ok(if p == "base.py" {
                text.clone()
            } else {
                String::new()
            })
        };
        let compiled = compile(&config, &read).unwrap();
        report::report(&config, &compiled).slag.len()
    };
    assert_eq!(slag("[g(x) for x in range(3)]"), 0);
    // It would be a name of the module, and is no local.
    assert_eq!(slag("g(y := 1)"), 1);
    assert_eq!(slag("[g(y := x) for x in range(3)]"), 1);
    assert_eq!(slag("@g(y := 1)\ndef h():\n    return 1"), 1);
}

#[test]
fn only_imports_of_one_package_may_bind_a_name_twice() {
    let slag = |text: &str| {
        let read = |p: &str| {
            let rest = "def f():\n    return math.sqrt(4.0)\n";
            Ok(if p == "base.py" {
                format!("{text}{rest}")
            } else {
                String::new()
            })
        };
        let config = config(&["base.f"], "");
        let compiled = compile(&config, &read).unwrap();
        report::report(&config, &compiled).not_lowered
    };
    assert_eq!(slag("import math\nimport math\n"), 0);
    assert_eq!(slag("import math.a\nimport math.b\n"), 0);
    assert_eq!(slag("math = 1\nimport math\n"), 1);
    assert_eq!(slag("import math\nmath = 1\n"), 1);
}

#[test]
fn async_functions_are_refused() {
    let config = config(&["base.f"], "");
    let read = |p: &str| {
        Ok(if p == "base.py" {
            "async def f():\n    return 1\n"
        } else {
            ""
        }
        .to_owned())
    };
    let compiled = compile(&config, &read).unwrap();
    assert_eq!(report::report(&config, &compiled).not_lowered, 1);
}

#[test]
fn a_receiver_the_source_does_not_name_may_be_any_model() {
    let (_, rows, _) = run(&config(&["shape.total"], ""));
    assert!(
        rows.contains("MAY_DISPATCH demo::shape::total demo::any::area"),
        "{rows:?}"
    );
    for model in ["shape", "circle"] {
        assert!(
            rows.contains(&format!("IMPLEMENTS demo::{model}::area demo::any::area")),
            "{rows:?}"
        );
    }
}

#[test]
fn a_call_that_leaves_the_slice_is_slag_until_it_is_declared() {
    let (code, rows, slag) = run(&config(&["circle.outside"], ""));
    assert_eq!(slag.len(), 1);
    assert!(
        slag[0].starts_with("method_not_resolved: recompute_everything at base.py:"),
        "{slag:?}"
    );
    assert!(
        code.contains("\"recompute_everything\""),
        "the call stays, and asks the host"
    );
    assert!(rows.contains("UNRESOLVED_CALL demo::circle::outside dynamic"));
    // `self.env['shape']` names the model, so this edge is certain.
    assert!(rows.contains("CALLS_RESOLVED demo::circle::outside demo::shape::total"));

    let (_, rows, slag) = run(&config(
        &["circle.outside"],
        "[boundary]\ncalls = ['recompute_everything']",
    ));
    assert!(slag.is_empty(), "{slag:?}");
    assert!(
        rows.contains("UNRESOLVED_CALL demo::circle::outside dynamic"),
        "a declared boundary is no edge either"
    );
}

/// The methods that `getattr` may give are those that the fixed parts of the
/// name leave possible.
#[test]
fn a_method_by_a_name_made_of_parts_is_compiled() {
    let text = "
class M(Model):
    _name = 'm'
    def show(self):
        return getattr(self, f'_as_{self.kind}_' 'text', None)()
    def other(self, name):
        return getattr(self, name)
    def _as_very_long_text(self):
        return 1
    def _as_long_text(self):
        return 1
    @property
    def _as_short_text(self):
        return 1
    def _as_text(self):
        return 2
    def _as_long_number(self):
        return 3
";
    let compiled = |root: &str| {
        let config = config(&[root], "");
        let read = |p: &str| Ok(if p == "base.py" { text } else { "" }.to_owned());
        let compiled = compile(&config, &read).unwrap();
        let code = emit::lib_rs(&config, &compiled);
        (code, report::report(&config, &compiled).slag)
    };
    let (code, slag) = compiled("m.show");
    let has = |name: &str| code.contains(&format!("fn m__{name}("));
    assert!(
        has("_as_long_text") && has("_as_very_long_text") && has("_as_short_text_get"),
        "{code}"
    );
    assert!(!has("_as_text") && !has("_as_long_number"), "{code}");
    assert!(slag.is_empty(), "{slag:?}");
    // Of a name that says nothing, nobody knows what it gives.
    let (_, slag) = compiled("m.other");
    assert!(
        slag.len() == 1 && format!("{slag:?}").contains("getattr()"),
        "{slag:?}"
    );
}

#[test]
fn a_generator_runs_as_it_is_asked_unless_it_is_declared() {
    let (code, _, slag) = run(&config(&["shape.names"], ""));
    assert!(slag.is_empty(), "{slag:?}");
    assert!(code.contains("items.give(") && !code.contains("yielded.push("));

    let eager = "[generators.eager]\n'shape.names.each' = 'list() reads it to its end'";
    let (code, _, slag) = run(&config(&["shape.names"], eager));
    assert!(slag.is_empty(), "{slag:?}");
    assert!(code.contains("yielded.push(") && !code.contains("not_lowered("));
}

#[test]
fn every_refusal_names_its_reason() {
    let (code, _, slag) = run(&config(
        &[
            "circle.locked",
            "circle.decorated",
            "circle.unknown",
            // What a class has is not what its records have.
            "shape.named",
            "shape.of_records",
            "shape.of_a_property",
            // Python makes a `PermissionError` of the first.
            "shape.denied",
            "shape.refused",
        ],
        "",
    ));
    let reasons: BTreeSet<&str> = slag.iter().filter_map(|s| s.split(':').next()).collect();
    assert_eq!(
        reasons,
        BTreeSet::from([
            "syntax_not_in_subset",
            "decorator_not_known",
            "name_not_resolved"
        ]),
        "{slag:?}"
    );
    assert_eq!(code.matches("rt::call::not_lowered(").count(), 8);
}

#[test]
fn the_boundary_cuts_where_the_slice_defines_a_method() {
    let (code, rows, slag) = run(&config(
        &["shape.total"],
        "[boundary]\ncalls = ['area']\ninstead = { area = 'measured' }",
    ));
    assert!(slag.is_empty(), "{slag:?}");
    assert!(!code.contains("shape__area"));
    assert!(rows.contains("UNRESOLVED_CALL demo::shape::total dynamic"));
}

#[test]
fn what_the_host_answers_instead_of_the_slice_needs_a_reason() {
    let read = |p: &str| Ok(if p == "base.py" { BASE } else { EXTENSION }.to_owned());
    let refused = |boundary: &str| {
        let compiled = compile(&config(&["shape.total"], boundary), &read);
        compiled.err().map(|e| e.to_string()).unwrap_or_default()
    };
    let undeclared = refused("[boundary]\ncalls = ['area', 'elsewhere']");
    assert!(undeclared.contains(": area (base.py:"), "{undeclared}");
    let unknown = refused("[boundary]\ncalls = ['elsewhere']\ninstead = { elsewhere = 'x' }");
    assert!(unknown.contains("names elsewhere"), "{unknown}");
    for reason in ["", "two\\nlines", "a\\tcell"] {
        let instead = format!("[boundary]\ncalls = ['area']\ninstead = {{ area = \"{reason}\" }}");
        assert!(refused(&instead).contains("the reason of area"), "{reason}");
    }

    let config = config(
        &["shape.total"],
        "[boundary]\ncalls = ['elsewhere', 'fetchall', 'area']\ninstead = { area = 'measured' }\nintake = { sql = ['cursor.py'], orm = ['model.py'] }",
    );
    let read = |p: &str| {
        match p {
        "cursor.py" => Ok("def own():\n    def elsewhere():\n        pass\nclass Cursor:\n    if own:\n        def fetchall(self):\n            pass\n".to_owned()),
        "model.py" => Ok("def browse():\n    pass\n".to_owned()),
        p => read(p),
    }
    };
    let compiled = compile(&config, &read).unwrap();
    let files = report::files(&config, &compiled);
    let ledger = &files["demo.boundary.tsv"];
    let rows: Vec<Vec<&str>> = ledger
        .lines()
        .skip(2)
        .map(|l| l.split('\t').collect())
        .collect();
    assert_eq!(rows[0][..3], ["area", "INSTEAD", "1"]);
    assert!(rows[0][3].contains("base.py:") && rows[0][3].contains(",ext.py:"));
    assert_eq!(rows[0][4], "measured");
    assert_eq!(rows[1], ["elsewhere", "NOT_FOUND", "0", "-", "-"]);
    assert_eq!(rows[2], ["fetchall", "SQL", "0", "cursor.py:6", "-"]);

    // `elsewhere` is answered by no known layer, and nothing claims one.
    let facts = ruff_spo_triplet::from_ndjson(&files["demo.boundary.spo.ndjson"]).unwrap();
    let facts: Vec<String> = facts
        .iter()
        .map(|t| format!("{} {} {}", t.s, t.p, t.o))
        .collect();
    assert_eq!(
        facts,
        [
            "demo:shape.total crosses_to demo:any.area",
            "demo:circle.area answered_by layer:instead",
            "demo:shape.area answered_by layer:instead",
            "demo:any.fetchall answered_by layer:sql",
        ]
    );
}

const ATTRIBUTES: &str = "
class Base(Model):
    _name = 'base'
    part = 'a'
    pair = part + 'b'
    _key = [pair, part]
    _plain = 'plain'
    label = fields.Char()
    def _twice(self):
        return [self._key, self._shown, self._plain, self.label]
    @property
    def _shown(self):
        return 'base'
class Heir(Model):
    _name = 'heir'
    _inherit = 'base'
    _plain = 'heir'
    @property
    def _shown(self):
        return super()._shown + self._name
    def rebound(self):
        self = self.browse(7)
        return super().rebound()
class Late(Model):
    _name = 'late'
    part = 'a'
    joined = part + 'b'
    part = joined + 'c'
    last = part + joined
    def f(self):
        return self.last
";

/// What is read and not called is compiled like a method without arguments.
#[test]
fn class_attributes_and_properties() {
    let compiled = |roots: &[&str]| {
        let config = config(roots, "[boundary]\nbase = ['rebound']");
        let read = |p: &str| Ok(if p == "base.py" { ATTRIBUTES } else { "" }.to_owned());
        let compiled = compile(&config, &read).unwrap();
        let slag = report::report(&config, &compiled).slag;
        let slag: Vec<_> = slag.into_iter().flat_map(|s| s.items).collect();
        (emit::lib_rs(&config, &compiled), slag)
    };
    let (code, slag) = compiled(&["base._twice", "heir.rebound"]);
    assert!(slag.is_empty(), "{slag:?}");
    for (model, name, ident) in [
        ("base", "_key@get", "base___key_get"),
        ("base", "_shown@get", "base___shown_get"),
        ("heir", "_key@get", "base___key_get"),
        ("heir", "_plain@get", "heir___plain_get"),
        ("heir", "_shown@get", "heir___shown_get"),
    ] {
        let row = format!("rt::Method {{ model: {model:?}, name: {name:?}, f: {ident} }}");
        assert_eq!(code.matches(&row).count(), 1, "{row}: {code}");
    }
    // A field is the host's.
    assert!(!code.contains("label_get"));
    assert!(code.contains("self::base___shown_get(ctx, rt::Args::new().pos("));
    // `super()` takes what its first parameter holds by then.
    assert!(code.contains("rt::ops::call_super(ctx, &rt::call::load(&l_self, \"self\")?"));
    // Two values of one name are not told apart.
    assert_eq!(compiled(&["late.f"]).1.len(), 1);
}

/// A property is cut off for `super()` too, and the host knows its name.
#[test]
fn the_boundary_cuts_a_property() {
    let config = config(
        &["heir._shown"],
        "[boundary]\ncalls = ['base._shown']\ninstead = { 'base._shown' = 'x' }",
    );
    let read = |p: &str| Ok(if p == "base.py" { ATTRIBUTES } else { "" }.to_owned());
    let compiled = compile(&config, &read);
    assert!(compiled.is_err(), "a property is no root");
    let config = self::config(
        &["heir.show"],
        "[boundary]\ncalls = ['base._shown']\ninstead = { 'base._shown' = 'x' }",
    );
    let text = ATTRIBUTES.replace(
        "    def rebound(self):",
        "    def show(self):\n        return self._shown\n    def rebound(self):",
    );
    let read = |p: &str| Ok(if p == "base.py" { &*text } else { "" }.to_owned());
    let compiled = compile(&config, &read).unwrap();
    let code = emit::lib_rs(&config, &compiled);
    assert!(!code.contains("fn base___shown_get("), "{code}");
    assert!(code.contains("\"_shown\", rt::Args::new())?"), "{code}");
    let ledger = &report::files(&config, &compiled)["demo.boundary.tsv"];
    assert!(ledger.contains("base._shown\tINSTEAD\t1\t"), "{ledger}");
}

/// What a model has under one name is what comes first in its lineage, be it
/// called or read.
#[test]
fn an_attribute_replaces_a_method_and_a_method_an_attribute() {
    let text = "
class A(Model):
    _name = 'a'
    _both = 'read'
    def _kind(self):
        return 'called'
    def f(self):
        return [self._kind, self._both]
class B(Model):
    _name = 'b'
    _inherit = 'a'
    _kind = 'read'
    def _both(self):
        return 'called'
";
    let config = config(&["a.f"], "");
    let read = |p: &str| Ok(if p == "base.py" { text } else { "" }.to_owned());
    let code = emit::lib_rs(&config, &compile(&config, &read).unwrap());
    for (model, name, there) in [
        ("a", "_kind", true),
        ("a", "_kind@get", false),
        ("a", "_both", false),
        ("a", "_both@get", true),
        ("b", "_kind", false),
        ("b", "_kind@get", true),
        ("b", "_both", true),
        ("b", "_both@get", false),
    ] {
        let row = format!("rt::Method {{ model: {model:?}, name: {name:?}, ");
        assert_eq!(code.contains(&row), there, "{row}: {code}");
    }
}

/// An attribute that names an earlier one has the very same value. A function
/// in a class body does not see the class.
#[test]
fn a_class_attribute_takes_what_another_has() {
    let text = "
import odoo.fields
from odoo import fields as kinds
from odoo.fields import Char
shared = 1
class M(Model):
    _name = 'm'
    shared = 'own'
    both = [shared, shared]
    changing = []
    copied = list(changing)
    named = (saved := [])
    later = [lambda: shared]
    bound = lambda self: 7
    mixed = [shared, lambda: shared]
    drawn = [x for x in shared]
    inner = [shared for x in ()]
    a, b = 1, 2
    one = odoo.fields.Char()
    two = kinds.Char()
    three = Char()
    def f(self):
        return [self.both, self.drawn]
    def g(self):
        return [self.later, self.inner]
    def h(self):
        return self.mixed
    def i(self):
        return self.copied
    def j(self):
        return self.named
    def k(self):
        return self.call(1 / 0)
    def l(self):
        return self.bound()
    def n(self):
        return ','.join(x for x in ['a', 'b'])
    @property
    def join(self):
        return 1
    @property
    def call(self):
        return lambda *given: 7
    def fields(self):
        return [self.one, self.two, self.three]
";
    let compiled = |root: &str| {
        let config = config(&[root], "");
        let read = |p: &str| Ok(if p == "base.py" { text } else { "" }.to_owned());
        let compiled = compile(&config, &read).unwrap();
        let failed = report::report(&config, &compiled).not_lowered;
        (emit::lib_rs(&config, &compiled), failed)
    };
    let (code, failed) = compiled("m.f");
    let taken = "let l_shared = self::m__shared_get(ctx, rt::Args::new())?;";
    assert_eq!((code.matches(taken).count(), failed), (2, 0), "{code}");
    let (code, failed) = compiled("m.g");
    assert_eq!(
        (code.contains("m__shared_get"), failed),
        (false, 0),
        "{code}"
    );
    // One name for the attribute and the constant of the module.
    assert_eq!(compiled("m.h").1, 1);
    // It may be read before or after a change of the other.
    assert_eq!(compiled("m.i").1, 1);
    assert_eq!(compiled("m.j").1, 1);
    // A property that is a function is called at once.
    let (code, failed) = compiled("m.k");
    assert_eq!(
        (code.contains("fn m__call_get("), failed),
        (true, 0),
        "{code}"
    );
    // What it is called with comes after it.
    let read_first = "n::_call)? { Some(f) => rt::call::call(ctx, &f, ";
    assert!(code.contains(read_first), "{code}");
    // A text has no property.
    let (code, failed) = compiled("m.n");
    assert_eq!((code.contains("m__join_get"), failed), (false, 0), "{code}");
    // One that is cut off is a method of the host.
    let own = config(
        &["m.k"],
        "[boundary]\ncalls = ['m.call']\ninstead = { 'm.call' = 'x' }",
    );
    let read = |p: &str| Ok(if p == "base.py" { text } else { "" }.to_owned());
    let own = emit::lib_rs(&own, &compile(&own, &read).unwrap());
    assert!(!own.contains("m__call_get"), "{own}");
    assert!(own.contains("None => rt::ops::call_method(ctx, "), "{own}");
    // One that belongs to the class is bound.
    let (code, failed) = compiled("m.l");
    let bound = code.contains("fn m__bound_get(") && code.contains("rt::ops::class_value(");
    assert_eq!((bound, failed), (true, 0), "{code}");
    let cut = config(
        &["m.k"],
        "[boundary]\ncalls = ['call']\ninstead = { call = 'x' }",
    );
    let read = |p: &str| Ok(if p == "base.py" { text } else { "" }.to_owned());
    let cut = emit::lib_rs(&cut, &compile(&cut, &read).unwrap());
    assert!(!cut.contains("m__call_get"), "{cut}");
    let (code, failed) = compiled("m.fields");
    assert_eq!((code.contains("@get"), failed), (false, 0), "{code}");
}

#[test]
fn the_host_answers_functions() {
    let text = "
from app.tools import shown, hidden
class M(Model):
    _name = 'm'
    def f(self):
        return map(shown, [shown(1, by=2)])
    def g(self):
        return hidden(1)
";
    let config = config(
        &["m.f", "m.g"],
        "[boundary]\nfunctions = ['app.tools.shown']",
    );
    let read = |p: &str| Ok(if p == "base.py" { text } else { "" }.to_owned());
    let compiled = compile(&config, &read).unwrap();
    assert_eq!(report::report(&config, &compiled).not_lowered, 1);
    let code = emit::lib_rs(&config, &compiled);
    assert_eq!(
        code.matches("ctx.host.function(ctx, \"app.tools.shown\", ")
            .count(),
        2
    );
    let ledger = &report::files(&config, &compiled)["demo.boundary.tsv"];
    assert!(ledger.contains("shown\tNOT_FOUND\t1\t-\t-\n"), "{ledger}");

    // One of the slice is cut off for a reason.
    let text = "def own():\n    return 1\nclass M(Model):\n    _name = 'm'\n    def f(self):\n        return own()\n";
    let read = |p: &str| Ok(if p == "base.py" { text } else { "" }.to_owned());
    let with = |instead: &str| {
        let boundary = format!("[boundary]\nfunctions = ['base.own']\n{instead}");
        let config = self::config(&["m.f"], &boundary);
        compile(&config, &read).map(|compiled| emit::lib_rs(&config, &compiled))
    };
    let error = with("").err().unwrap().to_string();
    assert!(error.contains("cuts base.own without a reason"), "{error}");
    let code = with("instead = { 'base.own' = 'x' }").unwrap();
    assert!(
        code.contains("ctx.host.function(ctx, \"base.own\", ") && !code.contains("fn base__own(")
    );
}

/// A call on a model that is known, and that has no such method, is not one of
/// the method that another model has.
#[test]
fn a_known_model_reaches_no_other() {
    let text = "class A(Model):\n    _name = 'a'\n    def f(self):\n        return self.area()\n\
                class B(Model):\n    _name = 'b'\n    def area(self):\n        return 1\n";
    let read = |p: &str| Ok(if p == "base.py" { text } else { "" }.to_owned());
    let compile = |boundary: &str| {
        let config = self::config(&["a.f"], boundary);
        let compiled = compile(&config, &read).unwrap();
        let open = compiled.program.open.iter().map(|o| o.what.clone());
        (emit::lib_rs(&config, &compiled), open.collect::<Vec<_>>())
    };
    let (code, open) = compile("");
    assert!(!code.contains("fn b__area("));
    assert_eq!(open, ["area"]);
    // Neither does a text that has a method of this name.
    let named = text.replace("area", "format");
    let read = |p: &str| Ok(if p == "base.py" { &*named } else { "" }.to_owned());
    let known = ruff_python_lower::compile(&self::config(&["a.f"], ""), &read).unwrap();
    assert!(known.program.open.iter().any(|o| o.what == "format"));
    // That the method of the other model is cut off does not declare it.
    let cut = "[boundary]\ncalls = ['b.area']\ninstead = { 'b.area' = 'x' }";
    assert_eq!(compile(cut).1, ["area"]);
}

#[test]
fn a_method_may_be_redefined_where_it_is_inherited() {
    let text = MIXED.replace("INHERIT", "'between'");
    let read = |p: &str| {
        Ok(match p {
            "base.py" => text.as_str(),
            "parts/a/b.py" => {
                "class A:\n    _inherit = 'shape'\n    def _own(self):\n        pass\n"
            }
            _ => "",
        }
        .to_owned())
    };
    let mut config = config(&["shape.ask"], "");
    config.slice.others = vec!["parts/*/*.py".into()];
    let compiled = compile(&config, &read).unwrap();
    let found = overrides::find(&config, &compiled, &["parts/a/b.py".into()], &read).unwrap();
    let found: Vec<_> = found.iter().map(|o| (&*o.model, &*o.name)).collect();
    assert_eq!(found, [("shape", "_own")]);
}

/// What only a named root reaches is compiled, and who redefines it is left
/// out. What a root reaches as well is not.
#[test]
fn what_only_a_named_root_reaches_is_redefined_by_nobody() {
    let text = "class M:\n    _name = 'm'\n    def f(self):\n        return self.g()\n    \
                def g(self):\n        return 1\n    def h(self):\n        return self.k() + self.g()\n    \
                def k(self):\n        return 2\n";
    let other = "class A:\n    _inherit = 'm'\n    def f(self):\n        pass\n    def g(self):\n        pass\n    \
                 def h(self):\n        pass\n    def k(self):\n        pass\n";
    let read = |p: &str| {
        Ok(match p {
            "base.py" => text,
            "parts/a/b.py" => other,
            _ => "",
        }
        .to_owned())
    };
    let found = |roots: &[&str], named: &[&str]| {
        let mut config = config(roots, "");
        config.slice.named = named.iter().map(|&n| n.to_owned()).collect();
        config.slice.others = vec!["parts/*/*.py".into()];
        let compiled = compile(&config, &read).unwrap();
        let code = emit::lib_rs(&config, &compiled);
        assert!(code.contains("fn m__h(") && code.contains("fn m__k("));
        let found = overrides::find(&config, &compiled, &["parts/a/b.py".into()], &read).unwrap();
        let names: Vec<String> = found.into_iter().map(|o| o.name).collect();
        names.join(" ")
    };
    assert_eq!(found(&["m.f"], &["m.h"]), "f g");
    assert_eq!(found(&["m.f", "m.h"], &[]), "f g h k");
    // The order of the two lists in the file changes nothing.
    assert_eq!(found(&["m.f"], &["m.h", "m.f"]), "f g");
    // Nor does it matter who redefines what lies behind a method set apart.
    let mut apart = config(&["m.f", "m.h"], "");
    apart.slice.apart = vec!["m.k".into()];
    apart.slice.others = vec!["parts/*/*.py".into()];
    let compiled = compile(&apart, &read).unwrap();
    assert!(emit::lib_rs(&apart, &compiled).contains("fn m__k("));
    let found = overrides::find(&apart, &compiled, &["parts/a/b.py".into()], &read).unwrap();
    let names: Vec<&str> = found.iter().map(|o| &*o.name).collect();
    assert_eq!(names, ["f", "g", "h"]);
    let behind = overrides::behind(&apart, &compiled, &["parts/a/b.py".into()], &read).unwrap();
    let names: Vec<&str> = behind.iter().map(|o| &*o.name).collect();
    assert_eq!(names, ["k"]);
    apart.slice.apart = vec!["m.nothing".into()];
    let refused = compile(&apart, &read).err().map(|e| e.to_string());
    assert_eq!(
        refused.as_deref(),
        Some("[slice] sets m.nothing apart, which is no method of it")
    );
    // What the host answers is not given a body that its callers would find.
    let mut config = config(
        &["m.f"],
        "[boundary]\ncalls = ['k']\ninstead = { k = 'the host has it' }",
    );
    config.slice.named = vec!["m.k".into()];
    let refused = compile(&config, &read).err().map(|e| e.to_string());
    assert_eq!(
        refused.as_deref(),
        Some("[slice] names m.k, which [boundary] has the host answer")
    );
    // A function of a module is no method, though it has the name of one.
    let text = format!("{text}def k():\n    return 3\n");
    let read = |p: &str| Ok(if p == "base.py" { &*text } else { "" }.to_owned());
    config.slice.named = vec!["base.k".into()];
    let compiled = compile(&config, &read).unwrap();
    assert!(emit::lib_rs(&config, &compiled).contains("fn base__k("));
}

/// An attribute of what another module has once is one of its value, unless the
/// config says what the whole name means.
#[test]
fn an_alias_of_a_constants_attribute_is_followed() {
    let text = "from ext import VALUE\nclass M:\n    _name = 'm'\n    def f(self):\n        return VALUE.upper()\n";
    let read = |p: &str| {
        Ok(match p {
            "base.py" => text,
            "ext.py" => "VALUE = 'x'\ndef shout():\n    return 'aliased'\n",
            _ => "",
        }
        .to_owned())
    };
    let code = |extra: &str| {
        let config = config(&["m.f"], extra);
        emit::lib_rs(&config, &compile(&config, &read).unwrap())
    };
    let aliased = code("[aliases]\n'ext.VALUE.upper' = 'ext.shout'");
    assert!(aliased.contains("fn ext__shout("), "{aliased}");
    // An alias of the value alone leaves the attribute one of the value.
    for extra in ["", "[aliases]\n'old.VALUE' = 'ext.VALUE'"] {
        let plain = code(extra);
        assert!(
            plain.contains("\"upper\"") && !plain.contains("shout("),
            "{plain}"
        );
    }
}

/// A stub asks the host for nothing.
#[test]
fn what_is_not_lowered_crosses_nowhere() {
    let boundary = "[boundary]\ncalls = ['lock']";
    let ledger = |body: &str| {
        let config = config(&["m.f"], boundary);
        let text =
            format!("class M:\n    _name = 'm'\n    def f(self):\n        self.lock()\n{body}");
        let read = |p: &str| Ok(if p == "base.py" { &text } else { "" }.to_owned());
        let files = report::files(&config, &compile(&config, &read).unwrap());
        files["demo.boundary.tsv"]
            .lines()
            .nth(2)
            .map(ToOwned::to_owned)
    };
    assert_eq!(ledger("").unwrap(), "lock\tNOT_FOUND\t1\t-\t-");
    let refused = ledger("        global G\n");
    assert_eq!(refused.unwrap(), "lock\tNOT_FOUND\t0\t-\t-");
}

#[test]
fn a_method_that_another_part_redefines_is_found_with_its_part() {
    let read = |p: &str| {
        Ok(match p {
            "base.py" => BASE,
            "ext.py" => EXTENSION,
            "parts/time/models/a.py" => {
                "class A:\n    _inherit = 'shape'\n    @api.depends('width')\n    def area(self):\n        pass\n    def own(self):\n        pass\n    @api.constrains('radius')\n    def _check(self):\n        pass\n    radius = fields.Float()\n    ratio = fields.Float(compute='_ratio', store=True)\n    shown = fields.Float(compute='_ratio')\n    copied = fields.Float(related='x.y', store=False)\n"
            }
            "parts/tax/models/b.py" => {
                "if B:\n    class B:\n        _inherit = ['circle', 'shape']\n        try:\n            def total(self):\n                def area(self):\n                    pass\n        finally:\n            pass\n"
            }
            p => panic!("{p} is read"),
        }
        .to_owned())
    };
    let mut config = config(&["shape.total"], "");
    config.slice.others = vec!["parts/*/models/*.py".into()];
    let compiled = compile(&config, &read).unwrap();
    let paths = [
        "parts/time/models/a.py",
        "parts/tax/models/b.py",
        "parts/time/tests/c.py",
        "parts/time/models/deep/d.py",
        "base.py",
    ];
    let paths = paths.map(ToOwned::to_owned);
    let found = overrides::find(&config, &compiled, &paths, &read).unwrap();
    let [table, facts] = overrides::files(&config, &found);
    assert!(
        table
            .1
            .contains("shape\tarea\tmethod\ttime\tparts/time/models/a.py:3\n")
    );
    let facts = ruff_spo_triplet::from_ndjson(&facts.1).unwrap();
    let facts: Vec<String> = facts
        .iter()
        .map(|t| format!("{} {} {}", t.s, t.p, t.o))
        .collect();
    // `own` was not compiled and nothing calls it, `circle` has no compiled
    // `total`, and the slice has no field `radius`. `shown` and `copied` have no
    // column.
    assert_eq!(
        facts,
        [
            "demo:shape has_callback constrains:demo:time/shape._check",
            "demo:time/shape.area virtually_overrides demo:shape.area",
            "demo:shape has_callback depends:demo:time/shape.area",
            "demo:shape has_field demo:time/shape.ratio",
            "demo:tax/shape.total virtually_overrides demo:shape.total",
        ]
    );
}

#[test]
fn a_context_manager_stops_where_it_yields() {
    let (code, _, slag) = run(&config(&["circle.watched"], ""));
    assert!(slag.is_empty(), "{slag:?}");
    let at = |text| {
        code.find(text)
            .unwrap_or_else(|| panic!("no {text} in {code}"))
    };
    let stop = at("rt::Suspended::new(");
    assert!(at("l_before.set(") < stop && stop < at("\"changed\""));

    // The body of a `with` runs once.
    let (_, _, slag) = run(&config(&["circle.each"], ""));
    assert!(
        slag[0].contains("this yield of a context manager"),
        "{slag:?}"
    );
}

#[test]
fn an_application_exception_needs_a_declaration() {
    let (_, _, slag) = run(&config(&["circle.refused"], ""));
    assert!(slag[0].contains("app.errors.AccessError"), "{slag:?}");

    let declared = "[exceptions]\n'app.errors.AccessError' = 'app.errors.UserError'\n\
                    'app.errors.UserError' = 'Exception'\n'app.errors.Lost' = 'app.errors.AccessError'";
    let (code, _, slag) = run(&config(&["circle.refused"], declared));
    assert!(slag.is_empty(), "{slag:?}");
    // It and what derives from it, but not what it derives from.
    assert!(
        code.contains(".kind, \"app.errors.AccessError\" | \"app.errors.Lost\")"),
        "{code}"
    );
}

#[test]
fn a_root_outside_the_slice_is_an_error() {
    let config = config(&["shape.missing"], "");
    let read = |_: &str| Ok(BASE.to_owned());
    let error = compile(&config, &read).err().unwrap().to_string();
    assert!(error.contains("shape.missing"), "{error}");
}

/// What every model derives from is compiled for each, but for what the boundary
/// and the runtime have, which is in the ledger.
#[test]
fn every_model_derives_from_the_base() {
    const ORM: &str = "from .fields_textual import Char
class BaseModel:
    label = Char()
    _order = 'id'
    _auto = False
    def _by(self):
        return [self._order, self._auto]
    def write(self, vals):
        return False
    @typing.overload
    def mapped(self, func): ...
    def mapped(self, func):
        return []
    def __len__(self):
        return 0
    def _names(self):
        return [self._label(r) for r in self]
    def _label(self, record):
        return record.name
    def _own(self):
        return 'base'
class Model(BaseModel):
    _auto = True
";
    let source = "class Extended(Model):
    _inherit = 'elsewhere'
    def _label(self, record):
        return 'x'
class Silent(Model):
    _name = 'silent'
    _own = None
class Base(AbstractModel):
    _inherit = 'base'
    def _own(self):
        return super()._own() + '+'
class Shape(Model):
    _name = 'shape'
    def _label(self, record):
        return 'shape ' + super()._label(record)
    def write(self, vals):
        return super().write(vals)
    def total(self):
        return [self._by(), self.label, self._names(), self._own(), self.env['other']._names(), self.mapped('name')]
";
    let read = |p: &str| Ok(if p == "orm.py" { ORM } else { source }.to_owned());
    let config = |class: &str| -> Config {
        toml::from_str(&format!(
            "namespace = 'demo'\nsource_env = 'X'\nsource_revision = 'r'\noutput = '.'\nharvest = '.'\n\
             [slice]\nroots = ['shape.total', 'shape.write']\n\
             modules = [{{ name = 'orm', path = 'orm.py' }}, {{ name = 'app', path = 'app.py' }}]\n\
             [slice.base]\nclass = '{class}'\nmodel = 'base'\n[boundary]\nbase = ['write']\n"
        ))
        .unwrap()
    };
    let missing = compile(&config("orm.Missing"), &read)
        .err()
        .unwrap()
        .to_string();
    assert!(missing.contains("orm.Missing"), "{missing}");

    let config = config("orm.BaseModel");
    let compiled = compile(&config, &read).unwrap();
    let slag = report::report(&config, &compiled);
    assert_eq!(slag.not_lowered, 0, "{:?}", slag.slag);
    let code = emit::lib_rs(&config, &compiled);
    let row = |model: &str, name: &str, ident: &str| {
        code.contains(&format!(
            "rt::Method {{ model: {model:?}, name: {name:?}, f: {ident} }}"
        ))
    };
    // A model outside the slice has it too.
    for model in ["", "base", "shape"] {
        assert!(row(model, "_names", "base___names"), "{model}: {code}");
        assert!(row(model, "_own", "base___own"), "{model}");
    }
    assert!(row("shape", "_label", "shape___label") && row("", "_label", "base___label"));
    // An attribute only where the class of the model is here, and only one that
    // the module's own classes leave as it is.
    for (model, has) in [
        ("base", true),
        ("shape", true),
        ("elsewhere", false),
        ("", false),
    ] {
        assert_eq!(row(model, "_order@get", "base___order_get"), has, "{model}");
    }
    assert!(!code.contains("_auto@get"), "{code}");
    // A field is the host's.
    assert!(!code.contains("label@get"), "{code}");
    // The host has what is below the slice.
    assert!(code.contains("call_super(") && !code.contains("base__write"));
    assert!(!code.contains("base__mapped") && !code.contains("base____len__"));
    let files = report::files(&config, &compiled);
    let rows: Vec<&str> = files["demo.boundary.tsv"]
        .lines()
        .filter(|l| l.contains("BY_HAND"))
        .collect();
    assert_eq!(
        rows,
        [
            "orm.BaseModel.mapped\tBY_HAND\t-\torm.py:12\trecords",
            "orm.BaseModel.__len__\tBY_HAND\t-\torm.py:14\trecords",
        ]
    );
}

/// A runtime that has what the source defines hides a copy: the table and the
/// facts say so.
#[test]
fn what_the_runtime_has_by_hand_is_in_the_ledger() {
    let source = "from tools import SQL, Other, frozendict
class Shape(Model):
    _name = 'shape'
    def total(self):
        return [SQL('x'), frozendict()]
";
    let read = |p: &str| {
        Ok(match p {
            "sql.py" => "class SQL:\n    pass\nclass Other:\n    pass\n",
            _ => source,
        }
        .to_owned())
    };
    let aliases = "[aliases]\n'tools.SQL' = 'odoo.SQL'\n'tools.frozendict' = 'odoo.frozendict'\n'tools.Other' = 'odoo.tools.misc.StackMap'\n";
    let text = format!("{aliases}[boundary]\nintake = {{ sql = ['sql.py'] }}");
    let config = config(&["shape.total"], &text);
    let compiled = compile(&config, &read).unwrap();
    let files = report::files(&config, &compiled);
    // The third is used by nobody, and of the second no source is known here.
    let ledger = &files["demo.boundary.tsv"];
    let rows: Vec<&str> = ledger.lines().filter(|l| l.contains("BY_HAND")).collect();
    assert_eq!(rows, ["tools.SQL\tBY_HAND\t-\tsql.py:1\todoo.SQL"]);
    let facts = &files["demo.boundary.spo.ndjson"];
    assert!(
        facts.contains("demo:tools.SQL") && facts.contains("layer:hand"),
        "{facts}"
    );
}

/// The host can answer for a member of a class that is no model, also where one
/// that derives from it defines the member again.
#[test]
fn the_boundary_cuts_members_of_a_class() {
    let text = "class Top:\n    def kept(self):\n        return self.cell(1)\n    def cell(self, x):\n        return x\n    \
                @property\n    def size(self):\n        return 1\n    @size.setter\n    def size(self, x):\n        pass\n\
                class Low(Top):\n    def cell(self, x):\n        return 2\n    def own(self):\n        return 3\n\
                class M(Model):\n    _name = 'm'\n    def f(self):\n        return [Low().kept(), Low().own(), Low().size]\n";
    let read = |p: &str| Ok(if p == "base.py" { text } else { "" }.to_owned());
    let with = |members: &str| {
        let mut config = self::config(&["m.f"], &format!("[boundary.members]\n{members}"));
        config.slice.classes = vec!["base.Top".into(), "base.Low".into()];
        compile(&config, &read).map(|compiled| {
            let slag = report::report(&config, &compiled).slag;
            (
                report::files(&config, &compiled),
                slag,
                emit::lib_rs(&config, &compiled),
            )
        })
    };
    let (_, _, code) = with("").unwrap();
    assert!(
        code.contains("fn base_Low__cell(") && code.contains("fn base_Top__cell("),
        "{code}"
    );
    let cut = "'base.Top' = { cell = 'kept elsewhere', size = 'measured' }";
    let (files, slag, code) = with(cut).unwrap();
    assert!(slag.is_empty(), "{slag:?}");
    assert!(
        !code.contains("__cell(") && !code.contains("__size"),
        "{code}"
    );
    assert!(
        code.contains("fn base_Low__own(") && code.contains("fn base_Top__kept("),
        "{code}"
    );
    assert!(code.contains("missing: &[\"cell\"]"), "{code}");
    let ledger = &files["demo.boundary.tsv"];
    let row = "base.Top.cell\tINSTEAD\t-\tbase.py:13,base.py:4\tkept elsewhere\n";
    assert!(ledger.contains(row), "{ledger}");
    assert!(ledger.contains("cell\tNOT_FOUND\t1\t-\t-\n"), "{ledger}");
    let facts = &files["demo.boundary.spo.ndjson"];
    assert!(facts.contains("demo:base_Top.cell"), "{facts}");
    // Also where one of them is the heir of the other.
    let both = "'base.Low' = { cell = 'here' }\n'base.Top' = { cell = 'there' }";
    let (_, slag, code) = with(both).unwrap();
    assert!(slag.is_empty() && !code.contains("__cell("), "{code}");
    for (members, why) in [
        ("'base.Low' = { kept = 'x' }", "names base.Low.kept"),
        ("'base.No' = { cell = 'x' }", "names base.No.cell"),
        ("'base.Top' = { cell = ' ' }", "the reason of base.Top.cell"),
    ] {
        let error = with(members).err().unwrap().to_string();
        assert!(error.contains(why), "{error}");
    }
}

/// A name that the host answers for of a class that is no model says nothing
/// about the records of a model.
#[test]
fn a_member_that_is_cut_is_no_method_of_a_model() {
    let text = "class Top:\n    def cell(self):\n        return 1\n\
                class M(Model):\n    _name = 'm'\n    def f(self):\n        return self.cell()\n";
    let read = |p: &str| Ok(if p == "base.py" { text } else { "" }.to_owned());
    let mut config = self::config(&["m.f"], "[boundary.members]\n'base.Top' = { cell = 'x' }");
    config.slice.classes = vec!["base.Top".into()];
    let compiled = compile(&config, &read).unwrap();
    let slag = report::report(&config, &compiled).slag;
    assert!(!slag.is_empty());
}

/// What a class body reads of itself is not known where the host answers it.
#[test]
fn a_class_does_not_copy_what_the_host_answers() {
    let text = "class Top:\n    size = 1\n    of = size\n    def f(self):\n        return self.of\n\
                class M(Model):\n    _name = 'm'\n    def f(self):\n        return Top().f()\n";
    let read = |p: &str| Ok(if p == "base.py" { text } else { "" }.to_owned());
    let slag = |members: &str| {
        let mut config = self::config(&["m.f"], &format!("[boundary.members]\n{members}"));
        config.slice.classes = vec!["base.Top".into()];
        let compiled = compile(&config, &read).unwrap();
        report::report(&config, &compiled).slag.len()
    };
    assert_eq!(slag(""), 0);
    assert_ne!(slag("'base.Top' = { size = 'x' }"), 0);
}

/// A static method is named by its class only where that is the one that runs.
#[test]
fn a_static_method_is_of_the_class_that_its_name_means() {
    let of = |name: &str, more: &str| {
        format!(
            "class {name}(Model):\n    _name = '{}'\n    @staticmethod\n    def times(of):\n        return of\n{more}",
            name.to_lowercase()
        )
    };
    let uses = ["Shape.times(1)", "list(map(Shape.times, [1]))"];
    let is_known = |used: &str, classes: &str, calls: &str| {
        let f = format!("    def f(self):\n        return {used}\n");
        let text = format!("{classes}class M(Model):\n    _name = 'm'\n{f}");
        let read = |p: &str| Ok(if p == "base.py" { &*text } else { "" }.to_owned());
        let config = self::config(&["m.f"], calls);
        let compiled = compile(&config, &read).unwrap();
        report::report(&config, &compiled).slag.is_empty()
    };
    // Each way to name it on its own.
    let slag = |classes: &str, calls: &str| {
        let known = uses.map(|used| is_known(used, classes, calls));
        assert_eq!(known[0], known[1], "{classes} {calls}");
        usize::from(!known[0])
    };
    let shape = of("Shape", "");
    assert_eq!(slag(&shape, ""), 0);
    // What the host has below the slice does not take the place of it.
    assert_eq!(slag(&shape, "[boundary]\nbase = ['times']\n"), 0);
    // The last class of the name has no such method, or the name is no class.
    for again in ["class Shape(Model):\n    _name = 'z'\n", "Shape = 1\n"] {
        assert_ne!(slag(&format!("{shape}{again}"), ""), 0, "{again}");
    }
    assert_ne!(slag(&of("Shape", "    times = 7\n"), ""), 0);
    for call in ["times", "shape.times"] {
        let calls = format!("[boundary]\ncalls = ['{call}']\ninstead = {{ '{call}' = 'x' }}\n");
        assert_ne!(slag(&shape, &calls), 0, "{call}");
    }
}

/// A call of `_()` says of which module it is and what the function around it
/// has, and the texts are listed.
#[test]
fn terms_know_their_module() {
    let text = "from odoo import _\nclass M(Model):\n    _name = 'm'\n    def f(self, **kwargs):\n        \
                return [_('One\\t%s', 1), self.env._('Two'), lambda: _('Three')]\n";
    let read = |p: &str| Ok(if p == "base.py" { text } else { "" }.to_owned());
    let mut config = self::config(&["m.f"], "");
    config
        .aliases
        .insert("odoo._".into(), "odoo.translate".into());
    let compiled = compile(&config, &read).unwrap();
    let code = emit::lib_rs(&config, &compiled);
    let calls: Vec<&str> = code.matches("rt::translate::told(ctx, \"base\"").collect();
    assert_eq!(calls.len(), 2, "{code}");
    let own = "[rt::Value::Unbound, l_kwargs.clone(), l_self.clone()]";
    assert_eq!(code.matches(own).count(), 1, "{code}");
    // The arguments come first, which may give the locals another value.
    let (args, locals) = (code.find("One").unwrap(), code.find(own).unwrap());
    assert!(args < locals, "{code}");
    assert!(
        code.contains("rt::translate::by(ctx, \"base\", &"),
        "{code}"
    );
    let files = report::files(&config, &compiled);
    let terms: Vec<&str> = files["demo.terms.tsv"].lines().skip(2).collect();
    let expected = [r#"base "One\t%s""#, r#"base "Three""#, r#"base "Two""#];
    assert_eq!(terms, expected.map(|row| row.replacen(' ', "\t", 1)));
    // Whoever translates in an object reads its `env`, so its class keeps that.
    let helper = "from odoo import _\nclass Helper:\n    @property\n    def env(self):\n        \
                  return 1\n    def text(self):\n        return _('Four')\n\
                  class M(Model):\n    _name = 'm'\n    def f(self):\n        \
                  return Helper().text()\n";
    let read = |p: &str| Ok(if p == "base.py" { helper } else { "" }.to_owned());
    let mut plain = self::config(&["m.f"], "classes = ['base']");
    plain.aliases.clone_from(&config.aliases);
    let compiled = compile(&plain, &read).unwrap();
    let code = emit::lib_rs(&plain, &compiled);
    assert!(code.contains("name: \"env\""), "{code}");
    // One that a constant of the module has, to be translated when it is read.
    let lazy = "class Lazy:\n    def __call__(self, text):\n        return text\n_lt = Lazy()\n\
                SAID = {'a': _lt('Five')}\nclass M(Model):\n    _name = 'm'\n    \
                def g(self, _lt):\n        return _lt('No term')\n    def f(self):\n        \
                return [SAID, self.g(len)]\n";
    let read = |p: &str| Ok(if p == "base.py" { lazy } else { "" }.to_owned());
    let files = report::files(&plain, &compile(&plain, &read).unwrap());
    let terms: Vec<&str> = files["demo.terms.tsv"].lines().skip(2).collect();
    assert_eq!(terms, ["base\t\"Five\""]);
    // Without a text the table is there and empty, in place of an old one.
    let config = self::config(&["m.f"], "");
    let read = |p: &str| {
        Ok(if p == "base.py" {
            "class M(Model):\n    _name = 'm'\n    def f(self):\n        return 1\n"
        } else {
            ""
        }
        .to_owned())
    };
    let files = report::files(&config, &compile(&config, &read).unwrap());
    assert_eq!(files["demo.terms.tsv"].lines().count(), 2);
}

/// A method of a part that is not installed leaves the one below it, also when
/// the method itself is not lowered, and the method below is among what it calls.
#[test]
fn a_part_that_is_not_lowered_leaves_the_method_below() {
    let text = EXTENSION.replace("return super().area() + 1", "return mystery()");
    let read = |p: &str| {
        Ok(if p == "base.py" {
            BASE.to_owned()
        } else {
            text.clone()
        })
    };
    let config = running();
    let compiled = compile(&config, &read).unwrap();
    let code = emit::lib_rs(&config, &compiled);
    let stub = code.split("pub fn shape__area(").nth(1).unwrap();
    let stub = &stub[..stub.find("\n}\n").unwrap()];
    let leaves =
        "if !rt::call::installed(ctx, \"ext\")? {\n        return self::shape__area__0(ctx, args);";
    assert!(stub.contains(leaves), "{stub}");
    assert!(stub.contains("rt::call::not_lowered("), "{stub}");
    let rows = &report::files(&config, &compiled)["demo.rows.tsv"];
    let called = "CALLS_RESOLVED\tdemo::shape::area\tdemo::base::shape::area\t";
    assert!(rows.lines().any(|row| row.starts_with(called)), "{rows}");
}

/// A part can be the first to define a method on a model that inherits it from
/// another model, and can give a method as a class attribute. Both leave what
/// is below them where the part is not installed. A method that nothing below
/// defines has nothing to leave, and neither has one of a model that the part
/// makes.
#[test]
fn a_part_leaves_what_a_model_inherits() {
    const BELOW: &str = "
def widened(self):
    return 1
class Mixin(Model):
    _name = 'mixin'
    def f(self):
        return 1
class M(Model):
    _name = 'm'
    _inherit = ['mixin']
    wide = widened
    def h(self):
        return self.wide()
";
    const ABOVE: &str = "
def narrowed(self):
    return 2
class M(Model):
    _inherit = 'm'
    wide = narrowed
    def f(self):
        return 2
    def g(self):
        return 3
class N(Model):
    _name = 'n'
    _inherit = ['mixin']
    def f(self):
        return 4
";
    let config = config(&["m.f", "m.g", "m.h", "n.f"], "parts = ''");
    let read = |p: &str| Ok(if p == "base.py" { BELOW } else { ABOVE }.to_owned());
    let compiled = compile(&config, &read).unwrap();
    let code = emit::lib_rs(&config, &compiled);
    let body = |name: &str| {
        let from = code.split(&format!("pub fn {name}(")).nth(1).unwrap();
        from[..from.find("\n}\n").unwrap()].to_owned()
    };
    let leaves = |to: &str| {
        format!("if !rt::call::installed(ctx, \"ext\")? {{\n        return self::{to}(ctx, args);")
    };
    let f = body("m__f");
    assert!(f.contains(&leaves("mixin__f")), "{f}");
    let wide = body("m__wide_get");
    assert!(wide.contains(&leaves("m__wide_get__0")), "{wide}");
    // Nothing below defines `g`, and `n` has no records without the part.
    for alone in ["m__g", "n__f"] {
        let alone = body(alone);
        assert!(!alone.contains("rt::call::installed"), "{alone}");
    }
}

/// A part that gives a class attribute the name of a method below it is not
/// lowered, and neither is the reverse: which of the two is below is not known.
#[test]
fn a_part_that_mixes_a_method_and_an_attribute_is_not_lowered() {
    const BELOW: &str = "
def widened(self):
    return 1
class M(Model):
    _name = 'm'
    wide = widened
    def f(self):
        return 1
    def h(self):
        return [self.wide(), self.f()]
";
    const ABOVE: &str = "
def other(self):
    return 2
class M(Model):
    _inherit = 'm'
    f = other
    def wide(self):
        return 2
";
    let config = config(&["m.h"], "parts = ''");
    let read = |p: &str| Ok(if p == "base.py" { BELOW } else { ABOVE }.to_owned());
    let compiled = compile(&config, &read).unwrap();
    let code = emit::lib_rs(&config, &compiled);
    for name in ["m.f", "m.wide"] {
        let refused = format!("{name} of ext, a method and a class attribute");
        assert!(code.contains(&refused), "no {refused} in {code}");
    }
    assert!(!code.contains("rt::call::installed"), "{code}");
}

/// What a part has below its own method is gone with the part: the method
/// leaves the nearest one that another part defines. A method with one below
/// it for one model and another for a model that inherits it is not lowered.
#[test]
fn a_part_leaves_what_another_part_defines() {
    const BELOW: &str = "
class P1(Model):
    _name = 'p1'
    def f(self):
        return 1
class P2(Model):
    _name = 'p2'
    _inherit = ['p1']
    def f(self):
        return 2
class M(Model):
    _name = 'm'
    _inherit = ['p1']
    def g(self):
        return 1
class C(Model):
    _name = 'c'
    _inherit = ['m', 'p2']
";
    const ABOVE: &str = "
class M(Model):
    _inherit = 'm'
    def f(self):
        return 3
    def g(self):
        return 2
    def alone(self):
        return 2
class Again(Model):
    _inherit = 'm'
    def g(self):
        return super().g()
    def alone(self):
        return 3
";
    let config = config(&["m.f", "m.g", "m.alone"], "parts = ''");
    let read = |p: &str| Ok(if p == "base.py" { BELOW } else { ABOVE }.to_owned());
    let compiled = compile(&config, &read).unwrap();
    let code = emit::lib_rs(&config, &compiled);
    let body = |name: &str| {
        let from = code.split(&format!("pub fn {name}(")).nth(1).unwrap();
        from[..from.find("\n}\n").unwrap()].to_owned()
    };
    // Both of the part's layers of `g` leave the one of the base.
    let leaves =
        "if !rt::call::installed(ctx, \"ext\")? {\n        return self::m__g__0(ctx, args);";
    for g in ["m__g", "m__g__1"] {
        let g = body(g);
        assert!(g.contains(leaves), "{g}");
    }
    // Nothing but the part defines `alone`.
    let alone = body("m__alone");
    assert!(!alone.contains("rt::call::installed"), "{alone}");
    // Below `m.f` is `p1.f` for `m` and `p2.f` for `c`.
    let f = body("m__f");
    assert!(f.contains("with more than one method below m"), "{f}");
    assert!(!f.contains("rt::call::installed"), "{f}");
}

/// What surrounds a `yield` and is to be done afterwards would not be done when
/// nobody asks for the next item.
#[test]
fn a_yield_that_something_is_done_after_is_refused() {
    let slag = |body: &str| {
        let text = format!("def f(self):\n    for n in (1, 2):\n{body}\n");
        let text = format!(
            "class M(models.Model):\n    _name = 'm'\n    {}",
            text.replace('\n', "\n    ")
        );
        let config = config(&["m.f"], "");
        let read = |p: &str| Ok(if p == "base.py" { text.as_str() } else { "" }.to_owned());
        let compiled = compile(&config, &read).unwrap();
        format!("{:?}", report::report(&config, &compiled).slag)
    };
    let why = "a yield in a with or a try with finally";
    let tried = |last: &str| {
        slag(&format!(
            "        try:\n            yield n\n        {last}:\n            self.x = n"
        ))
    };
    assert!(tried("finally").contains(why));
    assert!(slag("        with self.env.x():\n            yield n").contains(why));
    assert_eq!(tried("except ValueError"), "[]");
}
