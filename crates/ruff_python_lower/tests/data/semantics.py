"""Programs whose results the lowered Rust must share with CPython.

Every function named case_* takes nothing. `record.py` runs them on CPython and
writes what they return, or the exception they raise.
"""
import calendar
import hashlib
import json
import logging
import math
import re
from collections import Counter, defaultdict
from contextlib import ExitStack, contextmanager, nullcontext
from datetime import date, datetime, timedelta
from itertools import zip_longest

from dateutil.relativedelta import relativedelta

LIMITS = {'low': 0.1, 'high': 9.5}
LOG: list = []
WORD = re.compile(r'\w+')
_logger = logging.getLogger(__name__)
UNSET = object()
TWICE = 1
if LIMITS:
    TWICE = 2


def numbers(n, seed=7):
    """A fixed stream of floats of many magnitudes."""
    out = []
    state = seed
    for i in range(n):
        state = (state * 1103515245 + 12345) % 2147483648
        value = (state - 1073741824) / 1000003
        out.append(value * 10.0 ** (i % 13 - 6))
    return out


def case_sum_is_compensated():
    values = numbers(60)
    return [sum(values), sum(values[:9]), sum([0.1] * 10), sum([1e16, 1, -1e16]), sum([1e16, 1.0, -1e16]), sum([1, 2, 0.5, 3]), sum([True, 2])]


def case_float_repr():
    return numbers(40) + [1e16, 1e15, 123456789012345680.0, 1e-4, 1e-5, 5e-324, 1.7976931348623157e308, -0.0, 100.0, 0.1 + 0.2]


def case_round():
    out = []
    for value in numbers(26) + [0.5, 1.5, 2.5, -0.5, -1.5, 2.675, 1.005, 0.125, 0.375, 1e15 + 0.5]:
        out.append((round(value), round(value, 2), round(value, 0), int(value), math.floor(value), math.ceil(value), math.trunc(value)))
    return out


def case_division():
    out = []
    for a in (7, -7, 7.5, -7.5, 0, 0.3):
        for b in (2, -2, 0.1, -3.3):
            out.append((a / b, a // b, a % b))
    return out


def case_powers_and_logs():
    return [2 ** 10, 2 ** -1, 2.0 ** 0.5, (-8) ** 3, 0 ** 0, 2 ** (math.log2(1234.5678) - 50), math.log10(1 / 0.01), math.sqrt(2), math.copysign(3, -0.0)]


def case_formats():
    x = 1234.56789
    n = 3
    return [f'{x:.15e}', f'{x:.2f}', f'{x:.{n}f}', f'{0.000123:.2e}', f'{7:03d}', f'{-7:04d}', f'{x!r:s}', f'{n}{x}', '%.*f' % (2, 2.675), '%s-%05d' % ('a', 42), '%(a)s %(b).1f%%' % {'a': 'z', 'b': 2.25}, str(1.0), str(None), repr('it\'s'), f"{'ü'}"]


def case_ordering():
    rows = [(3, 'b'), (1, 'z'), (3, 'a'), (1, 'a'), (2, 'b')]
    return [
        sorted(rows), sorted(rows, key=lambda r: r[0]), sorted(rows, key=lambda r: r[0], reverse=True), sorted(rows, key=lambda r: (-r[0], r[1])),
        max(rows), min(rows, key=lambda r: r[1]), max([1, 1.0, True]), max([], default='none'), (1, 2) < (1, 2, 0), [1, 2.0] == [1.0, 2], 'a' < 'B',
    ]


def case_dictionary_order_and_keys():
    d = {'b': 1, 'a': 2}
    d['c'] = 3
    d['b'] = 4
    del d['a']
    d['a'] = 5
    d |= {'z': 0}
    e = {**d, 'b': 9}
    e.update(k=1)
    numeric = {1: 'int'}
    numeric[1.0] = 'float'
    numeric[True] = 'bool'
    popped = d.pop('c'), d.pop('nope', None)
    return [list(d.items()), e, numeric, popped, d.get('nope'), d.setdefault('n', []), {**{1: 2}} == {1: 2.0}, 'b' in d, dict.fromkeys('ab', 0), dict([(1, 2)], x=3)]


def case_aliasing():
    a = [1, 2]
    b = a
    b += [3]
    c = a + [4]
    d = defaultdict(lambda: {'n': 0.0, 'items': []})
    d['x']['n'] += 1.5
    d['x']['items'].append('i')
    d['y']
    grid = [[0] * 2] * 2
    grid[0][1] = 7
    t = (1,)
    s = t
    t += (2,)
    return [a, b is a, c, dict(d), grid, s, t]


def case_a_loop_sees_what_it_appends():
    items = [1]
    for item in items:
        if item < 5:
            items.append(item + 1)
    for item in items:
        if item == 99:
            break
    else:
        items.append('completed')
    n = 0
    while True:
        n += 1
        if n % 2:
            continue
        if n > 6:
            break
    return [items, item, n]


def case_closures_share_variables():
    factor = 100

    def to(v):
        return v * factor

    def back(v):
        return v / factor

    if factor > 1:
        factor = 10
        to, back = back, to
    adders = [lambda x: x + i for i in range(3)]
    count = 0

    def bump(by=1, *rest, scale=1, **named):
        nonlocal count
        count += by * scale + sum(rest) + sum(named.values())
        return count

    bump()
    bump(2, 3, 4, scale=10, other=5)
    bump(*[1, 1], **{'scale': 2})
    return [to(5), back(5), [f(10) for f in adders], count]


def case_comprehensions():
    x = 'outer'
    pairs = [(x, y) for x in range(3) if x != 1 for y in 'ab']
    nested = [[j for j in range(i)] for i in range(3)]
    return [pairs, x, nested, {k: v for v, k in enumerate('abc')}, sorted({v % 3 for v in range(9)}), sum(i * i for i in range(4)), ', '.join(str(i) for i in (1, 2))]


def case_short_circuits():
    seen = []

    def note(v):
        seen.append(v)
        return v

    results = [any(note(v) for v in (0, 1, 2)), all(note(v) for v in (3, 0, 4)), next(note(v) for v in (5, 6)), next((v for v in ()), 'none')]
    results.append(note(0) and note(7))
    results.append(note(8) or note(9))
    results.append(1 < note(3) < 5 > 2)
    results.append(5 < note(3) < note(100))
    results.append('' or 0.0 or None)
    return [results, seen]


def case_assignment_expressions():
    seen = [last := v for v in range(4) if (half := v / 2) > 0.4]
    if (n := len(seen)) > 2 and (m := n + 1):
        n += m
    pick = lambda v: (w := v * 2) + w
    adders = [lambda: last for _ in range(2)]
    last = 'now'
    return [seen, last, half, n, m, pick(3), adders[0](), date.max - date.min, (4, 5, 5).index(5), (4, 5, 5).count(5)]


def case_starred_targets():
    *path, name = 'a.b.c'.split('.')
    first, *rest = (1,)
    a, *b, c = range(5)
    out = [path, name, first, rest, a, b, c]
    for head, *tail in ([1, 2, 3], 'xy'):
        out.append((head, tail))
    d = {'a': 1, 'b': 2}
    out.append((d.popitem(), d))
    return out


def case_counters():
    a, b = Counter('aabbc'), Counter(v for v in 'abd')
    return [dict(a - b), dict(b - a), a['nope'], len(a), bool(a - a), isinstance(a, dict), isinstance(a, defaultdict), a == Counter('cbaba')]


def case_starred_target_too_short():
    a, *b, c = [1]
    return a


def case_generators_that_read_what_they_feed():
    items, seen, d = [], {0}, {}
    items.extend(v for v in [1, 1, 2, 1, 3] if v not in items)
    seen.update(v for v in range(6) if v - 1 in seen)
    d.update((k, len(d)) for k in 'aba')
    partial = []
    try:
        partial.extend(1 // v for v in (1, 0, 1))
    except ZeroDivisionError:
        partial.append('stopped')
    return [items, sorted(seen), d, partial]


def remember(v):
    LOG.append(v)
    return LOG


def case_module_state_is_shared():
    LOG.clear()
    remember(1)
    return [remember(2), remember is remember, remember == numbers, LOG is LOG]


def case_order_of_evaluation():
    log = []

    def note(v):
        log.append(v)
        return v

    d = {}
    d[note('key')]: int = note('value')
    d[note('k2')] = note('v2')
    return [log, d]


def case_sort_is_stable_both_ways():
    rows = [(i * 7 % 5, i) for i in range(40)]
    return [sorted(rows, key=lambda r: r[0]), sorted(rows, key=lambda r: r[0], reverse=True)]


def case_sort_of_values_without_order():
    return sorted([3, 'a', 1, 'b', 2] * 20)


def case_views_and_sets_compare():
    d = {'x': 1, 'y': [2]}
    e = {'y': [2], 'x': 1}
    return [d.keys() == e.keys(), d.items() == e.items(), d.keys() == {'x', 'y'}, {'x'} == d.keys(), {'x': 1}.items() == {('x', 1): 0}.keys(), d.values() == d.values(), d.keys() == ['x', 'y'], d.keys() != e.keys()]


def case_identity():
    t, s, f = (1, 2), frozenset('a'), lambda: 1
    u = t
    return [t is u, t is not u, s is s, f is f, f is not None, d_is(t), t is None]


def d_is(v):
    return v is v


def case_integer_edges():
    big = 2 ** 53 + 1
    return [
        big <= 2.0 ** 53, 2.0 ** 53 < big, big > 2.0 ** 53, sorted([big, 2.0 ** 53]), {9 * 10 ** 18: 'i'}.get(9.0e18), {-2 ** 62 - 2 ** 62: 'i'}.get(-2.0 ** 63),
        'ab' * True, [1] * False, (1,) * 2, True * 'x', int('1_000'), int(' -7 '), float('1_0.5'),
    ]


def case_strings_that_are_no_numbers():
    out = []
    for text in ('1__0', '_1', '1_', '', 'x', '1.5'):
        try:
            out.append(int(text))
        except ValueError:
            out.append('no')
        try:
            out.append(float(text))
        except ValueError:
            out.append('no')
    return out


def case_repeat_in_place():
    a = [1, 2]
    b = a
    a *= 2
    t = u = (1,)
    t *= 3
    return [b, a is b, t, u]


def case_percent_corners():
    return ['%*d|' % (-5, 3), '%*d|' % (5, 3), '%d' % -0.5, '%d' % -7.9, '%.3d' % 5, '%.3d' % -5, '%06.3d' % 7, '%.2r' % 'abc', '%.*f' % (-2, 1.5), '%05r' % 'a', '%5s|' % 'ab']


def case_set_text():
    return [str({1}), str(set()), str(frozenset()), str(frozenset([1])), '%s' % {('a', 1)}]


def case_finished_iterators():
    items = [1, 2]
    it = iter(items)
    first = [v for v in it]
    items.append(3)
    d = {1: 1}
    keys = iter(d)
    second = [v for v in keys]
    d[2] = 2
    back = reversed(items)
    last = [v for v in back]
    items.append(4)
    return [first, next(it, 'end'), second, next(keys, 'end'), last, next(back, 'end'), list(enumerate('ab', 5))]


def case_set_methods():
    s = {1}
    s.update()
    s.update([2], (3, 4))
    f = frozenset([1, 2])
    return [sorted(s), sorted(f.union([5], [6])), isinstance(f.union([5]), frozenset), f.issubset(s), f.copy() == f, s.union() is s]


def case_keywords_named_like_parameters():
    d = {}
    d.update(other=1, key=2)
    return [dict(iterable=5), d, defaultdict(None, iterable=1, default_factory=2)['iterable']]


def case_keyword_twice():
    def f(a, **kw):
        return a, kw
    return f(**{'a': 1}, a=2)


def case_getattr():
    day = date(2024, 5, 6)
    return [getattr(day, 'year'), getattr(day, 'nope', 'none'), hasattr(day, 'month'), hasattr(1, 'nope')]


def grouped(items, key=lambda item, by=1: item * by):
    groups = defaultdict(list)
    for item in items:
        groups[key(item)].append(item)
    return groups.items()


def chosen(key=lambda v: v):
    return key


def case_a_lambda_is_a_default():
    return [chosen() is chosen(), list(grouped([1, 2, 1])), list(grouped([1, 2, 3], lambda n: n % 2)), list(grouped([1, 2], key=str))]


def case_map_is_lazy():
    seen = []

    def note(value, by=10):
        seen.append(value)
        return value * by

    noted = map(note, [1, 2, 3], (1, 2))
    before = list(seen)
    first = next(noted)
    after = list(seen)
    return [before, first, after, list(noted), seen, list(map(int, '7,8'.split(','))), next(map(note, []), None)]


def case_map_raises_when_it_gets_there():
    numbers = map(int, ['1', 'x'])
    got = [next(numbers)]
    try:
        next(numbers)
    except ValueError:
        got.append('refused')
    return got


def case_map_ends_where_its_function_stops():
    stopped = map(next, [iter([1]), iter([]), iter([3])])
    found = [list(stopped), next(stopped)]
    numbers = []
    paired = map(lambda n: (n, next(numbers[0], None)) if n == 1 else n, [1, 2, 3])
    numbers.append(paired)
    return found + [list(paired), next(map(next, [iter([])]), 'none'), isinstance(paired, map), isinstance(iter([]), map)]


def case_next_leaves_a_map_to_its_function():
    held = []
    asked = map(lambda n: (n, isinstance(held[0], map), next(held[0], None)), [1, 2, 3, 4])
    held.append(asked)
    counted = map(lambda n: [n, *held[1]], [1, 2, 3])
    held.append(counted)
    return [next(asked), next(counted), list(asked)]


def case_not_lowered_is_a_name_bound_twice():
    return TWICE


def case_not_lowered_is_a_raise_with_a_cause():
    raise ValueError('x') from KeyError('y')


def case_not_lowered_is_a_nan_in_a_sequence():
    nan = float('nan')
    return sorted([1, 0], key=lambda at: (nan, at))


def case_not_lowered_is_sorting_many_nan():
    return sorted([1.0, float('nan'), 0.5] * 22)


def is_unset(value):
    return value is UNSET


def case_object_is_only_itself():
    other = object()
    held = {UNSET: 'unset', other: 'other'}
    return [
        is_unset(UNSET), is_unset(None), is_unset(object()),
        UNSET == UNSET, UNSET == other, UNSET != other, bool(UNSET), other in [UNSET], other in [UNSET, other],
        held[UNSET], held[other], held.get(object()), isinstance(UNSET, object), isinstance(UNSET, int),
    ]


def case_filter_is_lazy():
    asked = []

    def large(n):
        asked.append(n)
        return n > 2

    kept = filter(large, [1, 2, 3, 4])
    before = list(asked)
    first = next(kept)
    after = list(asked)
    return [
        before, first, after, list(kept), asked, ' - '.join(filter(None, ('a', '', None, 'b'))),
        list(filter(None, [0, 1, [], [0]])), isinstance(kept, filter), isinstance(kept, map), next(filter(None, []), 'none'),
    ]


def case_filter_ends_where_its_function_stops():
    held = [iter([1, 0]), 7]
    kept = filter(lambda n: next(held[0]), [1, 2, 3, 4])
    first = list(kept)
    held[0] = iter([1])
    return [first, list(kept)]


def case_filter_may_ask_itself():
    held = []
    kept = filter(lambda n: n == 1 and next(held[0], None), [1, 1, 2, 3, 1])
    held.append(kept)
    # Its source may ask it too, and so may that of a map.
    held.append(filter(None, map(lambda n: next(held[1], 0) if n == 1 else n, [1, 2])))
    held.append(map(lambda n: n * 10, map(lambda n: next(held[2], 0) if n == 1 else n, [1, 2, 3])))
    return [list(kept), list(held[1]), list(held[2])]


def case_iter_of_an_iterator_is_the_iterator():
    held = []
    kept = filter(lambda n: next(held[0], 0) if n == 1 else True, [1, 2])
    held.append(iter(kept))
    return [iter(kept) is kept, list(held[0])]


def case_filter_takes_no_names():
    return filter(function=None, iterable=[0, 1])


def case_sorting_without_an_order():
    found = [sorted([1.0, float('nan'), 0.5])]
    for size in (2, 3, 5, 8, 13, 21, 40, 63):
        sets = [{at * (n + 2) % 5 for n in range(1 + at * 7 % 4)} for at in range(size)]
        found.append([sum(a < b for b in sets) for a in sets])
        keys = [(at % 4, value, at % 5) for at, value in enumerate(sets)]
        for reverse in (False, True):
            order = sorted(range(size), key=lambda at: sets[at], reverse=reverse)
            found.append(order)
            found.append(sorted(range(size), key=lambda at: keys[at], reverse=reverse))
            found.append(sorted([at * 7 % 10 for at in range(size)], reverse=reverse))
    return found


def case_contains_is_a_function():
    known = {1, 2}
    has = known.__contains__
    known.add(3)
    return [
        list(filter(has, [0, 1, 3, 4])), [1, 2].__contains__(2), (1,).__contains__(2), {'a': 1}.__contains__('a'),
        'abc'.__contains__('bc'), frozenset([1]).__contains__(0),
        {'a': 1}.keys().__contains__('a'), {'a': 1}.items().__contains__(('a', 2)),
    ]


def case_contains_of_a_number():
    one = 1
    return [one.__contains__]


def case_contains_of_the_values_of_a_dict():
    values = {'a': 1}.values()
    return [values.__contains__]


def case_contains_takes_one_argument():
    return {1}.__contains__()


def case_json():
    return [
        json.dumps({'a': [1, 2.0, (True, None)], 1: -0.0, 2.5: 'x', None: {}, False: []}), json.dumps(1e16), json.dumps(1e-7),
        json.dumps('q"b\\s/\n\r\t\b\f\x00\x1f\x7f é € 😀'), json.dumps([float('inf'), -float('inf'), float('nan')]), json.dumps(()),
    ]


def case_json_of_itself():
    items = [1]
    items.append({'in': items})
    return json.dumps(items)


def case_json_twice_the_same():
    item = [1]
    return json.dumps([item, item, {'a': item}])


def case_json_of_a_date():
    return json.dumps([date(2024, 1, 1)])


def case_json_of_a_tuple_as_key():
    return json.dumps({(1, 2): 3})


def case_zip_longest():
    one = iter([1, 2, 3])
    shared = list(zip_longest(one, one))
    return [
        list(zip_longest([1, 2, 3], 'ab')), list(zip_longest([], (1,), {'k': 0}, fillvalue='-')), list(zip_longest()), list(zip_longest([], [])), shared,
    ]


def case_truth():
    one = 1
    return [bool(v) for v in (0, 0.0, -0.0, '', '0', [], [0], {}, None, (), (None,), 1e-300)] + [not [], not 'a', one == True, one is None, None is None]


def case_slices_and_unpacking():
    values = list(range(6))
    a, (b, c) = 1, 'xy'
    head = values[:2]
    return [values[-2:], values[1:-1], values[9:], 'hello'[1:3], (1, 2, 3)[-1], a, b, c, head, [*head, *'ab'], (0, *head), list(reversed(values)), list(zip(values, 'ab')), list(enumerate('ab', 1))]


def case_match():
    def kind(v):
        match v:
            case 0 | 1:
                return 'bit'
            case None:
                return 'none'
            case 'a' if len(v) > 5:
                return 'never'
            case other if other == 'a':
                return 'letter'
            case _:
                return 'else'
    return [kind(v) for v in (0, 1, True, None, 'a', 'b', 2.0)]


def case_module_names():
    return [LIMITS['low'], LIMITS.get('nope', 3), sorted(LIMITS.items()), len(numbers(3, seed=1))]


def case_strings():
    s = ' Total: 5 '
    return [s.strip(), s.split(), 'a,b,,c'.split(','), 'x' * 3, 'abc'.upper(), 'abc'.replace('b', 'BB'), 'abc'.startswith(('x', 'a')), 'ab' in 'cabd', 'a-b'.join(['1', '2']), (2.0).is_integer(), (2.5).is_integer()]


def case_isinstance():
    return [isinstance(1, int), isinstance(True, int), isinstance(1.0, int), isinstance({}, dict), isinstance('a', (list, str)), isinstance(None, object)]


def case_key_error():
    return {'a': 1}['b']


def case_zero_division():
    return 1 / 0


def case_unbound_local():
    if LIMITS['low'] > 1:
        late = 1
    return late


def case_type_error():
    return 1 + 'a'


def case_unhashable():
    return {[1]: 2}


def case_missing_argument():
    return numbers()


def case_changed_while_iterating():
    d = {1: 1}
    for k in d:
        d[k + 1] = 1
    return d


def case_raises():
    raise ValueError(f'bad {LIMITS["high"]}')


def case_too_many_values():
    a, b = [1, 2, 3]
    return a


def case_not_lowered_is_an_error():
    return [1, 2, 3][::2]


def case_dates():
    out = []
    for start in (date(2024, 1, 31), date(2023, 12, 1), date(2024, 2, 29), date(1, 1, 1), date(9999, 12, 31), date(1900, 2, 28)):
        for delta in (
            relativedelta(months=1), relativedelta(months=-1), relativedelta(day=1, months=1, days=-1), relativedelta(years=-4), relativedelta(months=25, day=31),
            relativedelta(weeks=2, days=-3), relativedelta(year=2025, month=2, day=30), relativedelta(months=-14), timedelta(days=40), timedelta(-1), timedelta(weeks=1),
        ):
            for sign in (1, -1):
                try:
                    out.append(start + delta if sign == 1 else start - delta)
                except (ValueError, OverflowError):
                    out.append(None)
    return out


def case_date_parts():
    day = date(2024, 2, 29)
    return [
        day, str(day), f'{day}', '%s' % day, day.year, day.month, day.day, day.weekday(), day.isoweekday(), day.isoformat(), day.toordinal(), day.strftime('%d.%m.%Y 100%%'),
        day.replace(day=1), day.replace(2023, 3), day.replace(month=12, day=31), date.fromisoformat('0987-06-05'), [int(v) for v in calendar.monthrange(2023, 2)], calendar.isleap(1900), int(calendar.weekday(2000, 1, 1)),
        isinstance(day, date), isinstance(day, datetime), isinstance('2024-01-01', date),
    ]


def case_date_order():
    days = [date(2024, 3, 1), date(2023, 12, 31), date(2024, 2, 29)]
    seen = {days[0]: 'a', date(2024, 3, 1): 'b'}
    return [sorted(days), max(days), days[0] > days[1], days[0] == date(2024, 3, 1), days[0] == '2024-03-01', seen, days[0] - days[1], (days[0] - days[1]).days, days[1] - days[0] < timedelta(0), bool(days[0] - days[0])]


def case_relativedelta_algebra():
    a = relativedelta(months=13, days=5, day=31)
    b = relativedelta(years=1, months=-14, day=1)
    return [a, b, a + b, a - b, b - a, -a, a == relativedelta(years=1, months=1, days=5, day=31), bool(relativedelta()), bool(relativedelta(day=1)), a.years, a.months, a.day, a.year, timedelta(1) * 3 - timedelta(5), relativedelta(days=False)]


def case_date_out_of_range():
    return date(2023, 2, 29)


def case_date_compared_with_a_string():
    return date(2023, 2, 28) < '2024'


def case_try():
    log = []

    def number(text):
        try:
            value = int(text)
        except ValueError:
            log.append('not a number')
            return -1
        else:
            log.append('else')
        return value

    def first(items):
        for item in items:
            try:
                if item == 0:
                    continue
                if item == 'stop':
                    break
                if 10 / item > 4:
                    return item
            except TypeError:
                log.append(item)
        else:
            return 'none'
        return 'stopped'

    results = [number('12'), number('x'), first([0, 5, 'a', 2]), first([9, 'stop', 2]), first([9])]
    try:
        try:
            {}['missing']
        except IndexError:
            log.append('never')
        except LookupError:
            log.append('lookup')
            raise
    except (TypeError, KeyError):
        log.append('again')
    try:
        try:
            log.append('try')
        except Exception:
            log.append('never')
        else:
            raise ValueError('from else')
    except Exception:
        log.append('outer')
    total = 0
    for i in range(6):
        try:
            for j in range(6):
                if j == i:
                    break
                if j > 3:
                    raise RuntimeError
                total += 1
            else:
                total += 100
        except ArithmeticError:
            total = -1
        except RuntimeError:
            total += 1000
            break
    return [results, log, total]


def case_an_except_lets_others_pass():
    try:
        return 1 / 0
    except (ValueError, KeyError):
        return 'caught'


def case_not_lowered_is_not_caught():
    try:
        return date(2024, 1, 1) + relativedelta(hours=1)
    except Exception:
        return 'caught'


@contextmanager
def noted(log, name, value=None):
    log.append(('enter', name))
    count = len(log)
    yield value
    count += 100
    log.append(('exit', name, count))


@contextmanager
def guarded(log, kind):
    """Handlers and `finally` around the yield."""
    try:
        log.append('open')
        yield 'guarded'
        log.append('went well')
    except ValueError:
        log.append(('caught', kind))
        if kind == 'other':
            raise KeyError(kind)
        if kind == 'again':
            raise
    finally:
        log.append('closed')
    log.append('after')


@contextmanager
def branching(log, inner):
    """A yield in each branch, one of them inside another manager."""
    if inner == 'none':
        log.append('no yield')
        return
    if inner:
        with noted(log, 'inner', 7) as seven, noted(log, 'second'):
            yield seven
            log.append('still inside')
    else:
        yield 0
        if log:
            return
        log.append('never')
    log.append('chosen')


@contextmanager
def twice():
    yield 1
    yield 2


@contextmanager
def refusing(log):
    try:
        raise ValueError('at the entry')
        yield
    finally:
        log.append('cleaned')


def case_with_runs_entry_body_and_exit():
    log = []
    manager = noted(log, 'a', 5)
    log.append('made')
    with manager as value:
        log.append(value)
    with noted(log, 'pair', (1, [2, 3])) as (one, (two, three)), noted(log, one) as nothing:
        log.append([one, two, three, nothing])
    return log


def case_with_leaves_as_the_body_does():
    log = []

    def early():
        with noted(log, 'early'):
            return 'returned'
        return 'not reached'

    result = [early()]
    for i in range(5):
        with noted(log, i):
            if i == 1:
                continue
            if i == 3:
                break
        result.append(i)
    return [result, log]


def case_with_passes_exceptions():
    out = []
    for kind in ('ends', 'other', 'again'):
        log = []
        try:
            with guarded(log, kind) as name:
                log.append(name)
                raise ValueError(kind)
            log.append('goes on')
        except KeyError:
            log.append('key error')
        except ValueError:
            log.append('value error')
        out.append(log)
    log = []
    with guarded(log, 'none'):
        pass
    try:
        with noted(log, 'not told'):
            raise TypeError
    except TypeError:
        log.append('type error')
    return out + [log]


def case_with_branches():
    out = []
    for inner in (True, False):
        log = []
        with branching(log, inner) as value:
            log.append(value)
        out.append(log)
    log = []
    try:
        with branching(log, 'none'):
            log.append('never')
    except RuntimeError:
        log.append('did not yield')
    try:
        with branching(log, True):
            raise ValueError
    except ValueError:
        log.append('through both')
    return out + [log]


def case_with_yields_twice():
    with twice() as value:
        return value


def case_with_raises_at_the_entry():
    log = []
    try:
        with refusing(log):
            log.append('never')
    except ValueError:
        log.append('raised')
    return log


def case_with_runs_a_manager_once():
    manager = noted([], 'once')
    with manager:
        pass
    try:
        with manager:
            pass
    except (AttributeError, RuntimeError):
        return 'refused'


def case_with_an_exit_stack():
    log = []
    with ExitStack() as stack:
        log.append(stack.enter_context(noted(log, 'first', 'v')))
        for i in range(2):
            stack.enter_context(noted(log, i))
        log.append('body')
    try:
        with ExitStack() as stack:
            stack.enter_context(guarded(log, 'ends'))
            stack.enter_context(guarded(log, 'again'))
            raise ValueError
        log.append('ended')
    except ValueError:
        log.append('never')
    with nullcontext(3) as three, nullcontext() as nothing:
        log.append((three, nothing))
    return log


def case_with_needs_a_manager():
    with 5:
        return 'entered'


def case_finally_always_runs():
    log = []

    def leave(how):
        for i in range(3):
            try:
                log.append((how, i))
                if how == 'return':
                    return 'body'
                if how == 'break':
                    break
                if how == 'raise':
                    raise ValueError
                if how == 'continue':
                    continue
                if how == 'caught':
                    raise KeyError
            except KeyError:
                log.append('handled')
            else:
                log.append('else')
            finally:
                log.append('finally')
                if how == 'override' and i:
                    return 'finally'
        return 'end'

    out = [leave(how) for how in ('return', 'break', 'continue', 'caught', 'override', 'plain')]
    try:
        leave('raise')
    except ValueError:
        out.append('raised')
    return [out, log]


@contextmanager
def recovering(log, how):
    """What fails before its yield is handled, and the next one is taken."""
    try:
        if how == 'raise':
            raise ValueError
        if how == 'skip':
            log.append('skipped')
        else:
            yield 'first'
            log.append('after first')
            return
    except ValueError:
        log.append('handled')
    finally:
        log.append('finally')
    with guarded(log, 'ends') as inner:
        if how == 'skip':
            raise ValueError
        yield inner
    if how == 'skip':
        yield 'last'
    log.append('end')


@contextmanager
def returning(log):
    try:
        with noted(log, 'left'):
            if log:
                return
            yield
    except RuntimeError:
        log.append('never')
    finally:
        log.append('finally')


def case_with_goes_on_after_a_handled_failure():
    out = []
    for how in ('raise', 'skip', 'plain'):
        log = []
        with recovering(log, how) as value:
            log.append(value)
        out.append(log)
    log = []
    try:
        with returning(log):
            log.append('never')
    except RuntimeError:
        log.append('no yield')
    return out + [log]


def case_with_enters_some_managers_again():
    log = []
    same = nullcontext('null')
    stack = ExitStack()
    stack.enter_context(noted(log, 'before'))
    for i in range(2):
        with same as value, stack as own:
            log.append((value, own is stack))
            own.enter_context(noted(log, i))
    return log


NUMBERS = (
    r'^(?P<prefix1>.*?)(?P<year>((?<=\D)|(?<=^))((19|20|21)?\d{2}))(?P<prefix2>\D+?)(?P<seq>\d*)(?P<suffix>\D*?)$',
    r'^(?P<prefix1>.*?)(?P<seq>\d{0,9})(?P<suffix>\D*?)$',
    r'^(?P<prefix1>.*?)(?P<year>((?<=\D)|(?<=^))((19|20|21)\d{2}|(\d{2}(?=\D))))(?P<prefix2>\D*?)(?P<month>(0[1-9]|1[0-2]))(?P<prefix3>\D+?)(?P<seq>\d*)$',
)


def case_re_match():
    out = []
    for text in ('INV/2024/00001', 'BNK1/24/03/7-x', '2024', 'x\n', '', 'RINV/2024/12/0042\n', 'Ä/19/٣'):
        for pattern in NUMBERS:
            match = re.match(pattern, text)
            out.append(match and [match.groupdict(), match.start(), match.end('seq'), match.groups('-'), match[0], match.group(1, 'seq')])
    match = re.match(r'(a)|(b)', 'b')
    return out + [match.start(1), match.end(1), match.groupdict(), match.group(), bool(match)]


def case_re_anchors_and_classes():
    return [
        bool(re.match('b', 'ab')), bool(re.search('b', 'ab')), bool(re.fullmatch('a|ab', 'ab')), bool(re.match('a|ab$', 'ab\n')),
        bool(re.fullmatch('ab', 'ab\n')), bool(re.search(r'ab\Z', 'ab\n')), re.findall(r'[]a[&&-]', 'a]b[&-'), re.findall(r'[^]\w]', 'a]b é!'),
        re.findall(r'\w+|\s', 'né ٣_x\x1c-²'), re.findall(r'\W|\S', 'a b'), re.findall(r'[\s\d]', 'a 1\x1f'),
    ]


def case_re_findall_and_sub():
    return [
        re.findall(r'\b(prefix\d|seq|year)\b', NUMBERS[0]), re.findall(r'(\d)(\D)?', '1a2'), re.findall('x*', 'axxb'),
        re.sub(r'\?P<\w+>', '?:', NUMBERS[1]), re.sub('x*', '-', 'abxd'), re.sub('a', 'b', 'aaa', count=2), re.sub(r'\D', '', 'a1b2'),
        re.sub('[ab]', lambda m: m.group().upper() + str(m.start()), 'xaéb'), WORD.findall('a b'), WORD.sub('x', 'a b'), WORD.match(' a'),
        re.match(WORD, 'ab c').end(),
    ]


def case_re_no_such_group():
    return re.match('a', 'a').group('b')


def case_str_format():
    values = {'seq': 7, 'seq_length': 5, 'name': 'x'}
    return [
        '{name}/{seq:0{seq_length}d}'.format(**values), '{} {}'.format(1, 'a'), '{1}{0}{1!r}'.format('a', 'b'), '{{{}}}'.format(2),
        '{:{}}|{:.2f}'.format('a', 4, 1.005), '{!s:5}|'.format('ab'), '{:}'.format(None), 'none'.format(1), '{0:{1}}'.format(3, ''),
    ]


def case_str_format_missing():
    return '{name}'.format(other=1)


def case_str_format_too_few():
    return '{} {}'.format(1)


def case_str_format_unbalanced():
    return '{} }'.format(1)


def case_str_format_mixed():
    return '{} {0}'.format(1)


def case_str_padding():
    return [
        '7'.zfill(3), '-7'.zfill(4), '+'.zfill(2), 'abc'.zfill(2), 'a'.ljust(3) + '|', 'é'.rjust(3, '0'), 'ab'.ljust(-1, '.'),
        '12'.isdigit(), ''.isdigit(), '1a'.isdigit(), '-1'.isdigit(),
        [[s.isascii(), s == 'é' or [s.isalnum(), s.isalpha(), s.isdecimal(), s.isnumeric()]] for s in ('', 'a1', 'ab', '12', 'a-', 'é')],
        'INV/1'.removeprefix('INV'), 'INV/1'.removeprefix('X'), 'INV/1'.removesuffix('/1'), 'x'.removesuffix(''),
    ]


def case_set_intersection():
    some = {1, 2, 3}
    return [
        sorted(some.intersection([2, 3, 4], (3,))), sorted(some.difference([1], {2})), sorted(some.intersection()), frozenset([1]).difference([1]),
        some == {1, 2, 3},
    ]


def case_logging_returns_nothing():
    return [_logger.info('a %s', 1), _logger.warning('b', exc_info=False), __name__]


def flattened(items):
    for item in items:
        if item == 'stop':
            return
        yield from item
        yield len(item)


def case_yield_from():
    return list(flattened(['ab', (1, 2), {'k': 0}, 'stop', 'c']))


@contextmanager
def failing_again():
    yield
    yield 1 / 0


def case_with_evaluates_the_second_yield():
    with failing_again():
        pass


def case_a_raise_in_finally_raises_what_is_pending():
    out = []
    for inner in (True, False):
        try:
            try:
                raise ValueError
            except ValueError:
                try:
                    if inner:
                        raise TypeError
                finally:
                    raise
        except TypeError:
            out.append('type error')
        except ValueError:
            out.append('value error')
    try:
        try:
            out.append('nothing to raise')
        finally:
            raise
    except RuntimeError:
        out.append('runtime error')
    return out


def case_a_raise_in_finally_may_come_twice():
    out = []
    for wanted in (0, 1, 5):
        try:
            try:
                raise KeyError
            finally:
                for i in range(3):
                    if i == wanted:
                        raise
                if wanted > 3:
                    raise
                out.append('not reached')
        except KeyError:
            out.append(wanted)
    try:
        raise ValueError
    except ValueError:
        for i in range(2):
            try:
                raise
            except ValueError:
                out.append(i)
    return out


def case_moments():
    early, late = datetime(2024, 2, 29), datetime(2024, 2, 29, 23, 5, 7, 120)
    return [
        early.date(), late.date() == date(2024, 2, 29), str(early), str(late), early < late, early == datetime(2024, 2, 29, 0, 0),
        {early: 1}.get(datetime(2024, 2, 29)), early, late, datetime(1999, 12, 31, 1, 2, 3), bool(early), early == early.date(),
        early.isoformat(), late.isoformat(), isinstance(late, date), isinstance(late, datetime), early is early, early is late,
        [late.year, late.month, late.day, late.hour, late.minute, late.second, late.microsecond],
    ]


def case_inverted():
    return [~5, ~-1, ~0]


def case_not_implemented():
    value = NotImplemented
    return [value is NotImplemented, value is None, value == NotImplemented]


def case_moment_out_of_range():
    return datetime(2024, 2, 29, 24)


def case_hashes():
    text = 'Grüße, {"a":1}'
    return [
        hashlib.sha256(text.encode('utf-8')).hexdigest(), hashlib.sha256('a'.encode()).hexdigest(), hashlib.sha256().hexdigest(),
        'a'.encode() == 'a'.encode('utf-8'), 'a'.encode() == 'a', bool(''.encode()),
        len('Grüße'.encode()), str('Grüße'.encode()), repr('\\ \'\n\t\r\0'.encode()), repr('"\''.encode()), 'a'.encode('utf-8', 'strict'), 'a'.encode(errors='ignore'),
    ]


def case_json_as_asked():
    value = {'b': [1, {'z': 1, 'é': 2, 'a': None}], 'a': 'é"', 'B': (), 'ab': {}}
    return [
        json.dumps(value, sort_keys=True, ensure_ascii=True, indent=None, separators=(',', ':')),
        json.dumps(value, sort_keys=True), json.dumps(value, ensure_ascii=False), json.dumps(value, separators=(';', '=')),
        json.dumps({2: 1, 1.5: 2, True: 3}, sort_keys=True), json.dumps('\x00\x1f\x7f é', ensure_ascii=False),
    ]


def case_json_keys_without_an_order():
    return json.dumps({1: 1, 'a': 2}, sort_keys=True)


def case_digits_of_other_scripts():
    return [int('٠٠٠٧'), int('１２'), int(' ९_९ '), int('-٣'), int('1٢'), date(2005, 1, 2).strftime('%y%m'), date(1999, 1, 2).strftime('%y')]


def case_encoded_with_a_null():
    return 'a'.encode(errors='bad\0')


def case_managers_are_equal_to_themselves():
    null, stack = nullcontext(), ExitStack()
    return [
        null == null, null == nullcontext(), [stack, null].count(stack), isinstance(stack, ExitStack), isinstance(null, nullcontext),
        isinstance(noted([], 'a'), nullcontext), isinstance(null, ExitStack), WORD == re.compile(r'\w+'), WORD == null,
    ]


@contextmanager
def replacing():
    try:
        yield
    finally:
        raise ValueError


def case_not_lowered_is_not_replaced_by_an_exit():
    try:
        with replacing():
            return date(2024, 1, 1) + relativedelta(hours=1)
    except ValueError:
        return 'replaced'
