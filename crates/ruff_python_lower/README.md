# ruff_python_lower

Lowers a declared slice of a Python code base to Rust. It is the Python
counterpart of `rails-compiler`: it takes method bodies, where `ruff_python_spo`
takes facts about them.

```sh
<SOURCE>=<checkout> cargo run -p ruff_python_lower -- <config.toml>
```

## Input

One TOML file, and nothing else, names the application:

- `[slice]`: the source files in load order (a later file's method overrides an
  earlier one's) and the roots. What a root reaches is compiled too. `others`
  are patterns of files outside the slice, as `addons/*/models/*.py`, that are
  searched for what else has a say in a compiled model: a method or a field that
  is defined again, and a method that the framework calls by itself
  (`api.constrains`, `api.depends`, `api.ondelete`, `api.onchange`).
  `named` are more roots that get a body under their name and that nothing
  calls where the program runs: what only they reach is compiled like the rest,
  and `others` leaves out who defines it again. `apart` are methods where the way
  from the roots ends, though one of them calls it: it counts as named. A call
  still runs it, so the program has to refuse there what it did not ask for.
  Who defines again what lies behind them is in a table of its own,
  `<namespace>.overrides.apart.tsv`.
  `classes` are the classes that are no models, by qualified name or by module.
  A module with `beside = true` is read next to the config file, as one of
  Python's own library.
- `[slice.base]`: the `class` that every model derives from, by qualified name,
  and the `model` that stands for it. Its methods are compiled for every model of
  the slice, and for the others in `METHODS` under the name `""`, except for those
  that the boundary answers or that records have from the runtime. Its class
  attributes are only those of models whose own class is in the slice.
- `[decorators]`: which of Python's own decorators one of the application works
  as in a class: `property`, `cached_property`, `class_property` or
  `transparent`. A method of a model may have one that is `transparent`, or
  `kept`: what the method gives is kept, by the model and by the texts that the
  decorator is given, each an expression over the arguments
  (`@ormcache('self.id')`), until the host calls `Ctx::forget`. One that is
  `conditional` stands for the `kept` one that is its second argument: whether it
  applies that is its first one, and to list it says that it does.
- `[aliases]`: what a name that leaves the slice means, as a primitive of
  `ruff_python_polyfill` or as the slice module that defines it.
- `[boundary]`: `calls` are the methods the host answers, also where the slice
  defines them: a name, or `model.method` for that model alone. `base` are the
  names that the framework defines below the slice, as `write` in an ORM: the
  slice's own definitions are compiled, and the last `super()` and the models
  without one ask the host. `functions` are functions of modules, by qualified
  name, that the host answers, as one that formats for the user's language.
- `[boundary.instead]`: those the slice does define, each with the reason why the
  host answers instead. The run stops when one is missing, so that nothing is
  written by hand unnoticed that could be compiled.
- `[boundary.intake]`: files that are only searched, by the layer they belong to,
  as in `sql = ["odoo/sql_db.py"]`. What the slice does not define is looked up
  there.
- `[generators.eager]`: generator functions and expressions (`<path>.<genexpr>`) that may run to their end before
  their consumer starts, each with the reason why that makes no difference. An
  expression has to be here, unless it is the only argument, given by position, of
  `extend()` or `update()` of a list, a set or a dictionary. A function that is not runs up to each `yield` as it
  is asked, on a stack of its own, as in Python.
- `[exceptions]`: the application's exception classes and what each derives
  from, so that an `except` catches what it does in Python.

The checkout must be at `source_revision`.

## Output

- `lib.rs`: one function per definition, with its source lines, and three
  tables: `METHODS` by model and name, `FUNCTIONS` by qualified name and
  `CLASSES`.
- `<ns>.rows.tsv`, `<ns>.files.tsv`, `<ns>.residuals.tsv`: the calls as a store
  that `lance-graph-codegraph` opens. A call is `CALLS_RESOLVED` when the source
  names the callee, `MAY_DISPATCH` when the receiver's model is only known at run
  time (its object is `<ns>::any::<method>`, which every model's own method
  `IMPLEMENTS`), and `UNRESOLVED_CALL`
  when the host answers it.
- `<ns>.boundary.tsv`: what the host answers, how many functions ask for it, and
  where the source defines it. `INSTEAD` is what the slice has itself, with the
  declared reason: that is left to melt. Otherwise the kind is the layer of the
  intake that defines it, which says what shape the answer must have, or
  `NOT_FOUND`, which says that the intake must grow. `BY_HAND` is what the
  source defines and an alias gives to the runtime, which has a copy written by
  hand, and what `[slice.base]` defines and records have from there: that is left
  to melt too.
- `<ns>.boundary.spo.ndjson`: the same as facts of `ruff_spo_triplet`, for the
  graph that holds the harvest: `crosses_to` for each function that asks, and
  `answered_by` for the layer that answers.
- `<ns>.overrides.tsv` and `<ns>.overrides.spo.ndjson`: with `others`, what
  the files outside the slice add or define again, each with the part of the
  application it belongs to (what the first `*` stands for). As a fact:
  `odoo:hr_timesheet/account_analytic_line.write virtually_overrides
  odoo:account_analytic_line.write`.
- `<ns>.report.json`: what was lowered, the primitives used, and the slag.

The exit status is 1 when a reached function was not lowered.

## Classes

A class of `classes` stands in `CLASSES` with its method resolution order and how
each member is bound. It is compiled as far as the program names its members,
with all its special methods; any other name raises `NotLoweredError`. What a
module does with its functions when it is imported (`@register(...)`) happens in
source order before one of its constants is read.

## Inheritance

A model has the methods of the models it inherits from, and `super()` goes to
the next definition, in Python's method resolution order, also of another method
than the one it is in. Where that order is
not in the source, or where the next one differs between the models that share a
method, `super()` is refused. A model outside the slice that is inherited too is
the host's: it is asked last, so what such a model does before a mixin of the
slice is for the host to know.

A property, and a class attribute that is no field, is compiled as a method
without arguments and stands in `METHODS` as `name@get`. An attribute's value is
made once and shared, as in Python.

## Context managers

`with` enters its manager, runs its body and leaves it, however the body ended;
an exit may end the exception. A function decorated with `contextmanager` becomes
two halves that share its locals: what runs up to the `yield`, and what runs
after it, with the `except` and `finally` around it. A `yield` may stand in
branches, in `with` and in `try`; one in a loop, in an `except` or a `finally`,
or in a `try` with an `else`, is refused. `contextlib.ExitStack`,
`contextlib.nullcontext` and `contextlib.suppress` are primitives, and a host
makes its own managers with
`ruff_python_polyfill::context::{manager, leaving}`.

## Slag

A function with one construct outside the subset is not lowered at all. Its stub
raises `NotLoweredError`, so it can never pass for a result. Each residual names
the reason, the place and what would melt it: a config row, a primitive, or an
extension of this crate. Not in the subset today: `except ... as`,
`async`, `global`, classes and imports inside functions, slices with a step,
slice assignment, structural patterns, defaults that are not literals or lambdas
that use only their parameters, and generator expressions whose consumer may
stop early (except `any`, `all` and `next`, which stop where Python does).

## Why the result can be trusted

`tests/semantics.rs` runs the lowered Rust of `tests/data/semantics.py` and
compares it with what CPython recorded for the same functions: arithmetic,
compensated `sum`, rounding, formatting, regular expressions, ordering, aliasing, closures,
short-circuiting, exceptions, dates and `relativedelta`. An application adds its own oracle on top.

`ruff_python_polyfill` documents where it differs from CPython on purpose:
64-bit integers that raise on overflow, sets in insertion order, and dates
without a time of day.
