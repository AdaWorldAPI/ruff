"""Programs whose results the lowered Rust must share with CPython.

Every function named case_* takes nothing. `record.py` runs them on CPython and
writes what they return, or the exception they raise.
"""
import ast
import base64
import binascii
import calendar
import copy
import enum
import functools
import hashlib
import hmac
import itertools
import json
import logging
import math
import operator
import re
import sys
import textwrap
import types
import urllib.parse
from collections import Counter, defaultdict, deque
from collections.abc import Iterable, Sized
from contextlib import ExitStack, contextmanager, nullcontext, suppress
from datetime import date, datetime, time, timedelta
from functools import cached_property
from itertools import zip_longest
from operator import attrgetter as reads
from typing import NamedTuple
from urllib.parse import unquote_plus

from dateutil.relativedelta import relativedelta
from markupsafe import Markup, escape, escape_silent

import hooks
import registry

LIMITS = {'low': 0.1, 'high': 9.5}
LOG: list = []
WORD = re.compile(r'\w+')
_logger = logging.getLogger(__name__)
UNSET = object()
TWICE = 1
# Nothing, in a way that is not lowered: the configuration says what it is.
NOT_HERE = f'{TWICE=}' and None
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


def case_formats_with_a_fill():
    n, text, x = 42, 'ab', -1.5
    out = [f'{n:0>10}', f'{n:*<6}', f'{n:^7}', f'{-n:_=8}', f'{-n:0>6}', f'{n:>5}', f'{text:>5}', f'{text:.^7}', f'{text:0<4}', f'{text:é^5}', f'{x:x>8.2f}', f'{x:<8.1f}|', f'{x:=08.1f}', f'{-n:<05}', f'{text:>05}', f'{text:05}', f'{text: >05}', f'{n: >05}', f'{-n: >06}', f'{2147483647 - 5:0>10}']
    try:
        f'{text:=5}'
    except ValueError as e:
        out.append(str(e))
    return out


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


class Gathering:
    """Its methods have the names of those that take one item after the other."""
    def __init__(self):
        self.calls = []

    def update(self, items):
        self.calls.append(list(items))

    def extend(self, items):
        self.calls.append(sorted(items))


def case_generators_for_a_method_of_a_class():
    gathering, of = Gathering(), [3, 1, 2]
    gathering.update(v * 2 for v in of if v > 1)
    gathering.extend(v for v in of)
    # The same generator where a dictionary takes the items, up to one that is no pair.
    seen = {}
    for to in (gathering, seen):
        try:
            to.update((v, v) if v else 0 for v in (3, 0, 1))
        except TypeError:
            seen['stopped'] = True
    return [gathering.calls, seen]


def case_not_lowered_is_a_generator_for_a_method_of_a_class():
    gathering = Gathering()
    gathering.update(v for v in [1])
    return gathering.calls


class WithoutUpdate:
    pass


def case_generators_for_a_method_that_a_class_has_not():
    try:
        WithoutUpdate().update(v for v in [1])
    except AttributeError as e:
        return str(e)


def case_text_found_from_the_end():
    return ['añb.ñb'.rfind('b'), 'añb.ñb'.rfind('ñ'), 'añb.ñb'.find('ñ'), 'ab'.rfind('c'), 'añ'.rfind(''), ''.rfind('a')]


def case_the_index_of_a_text():
    line = 'ñ %(zip)s %(city)s'
    found = [line.index('city'), line.rindex('%'), line.index(''), sorted(['city', 'zip'], key=line.index)]
    for missing in (line.index, line.rindex):
        try:
            missing('state')
        except ValueError as e:
            found.append(str(e))
    return found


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


def case_views_and_what_is_no_set():
    d = {'x': 1, 'y': 2, 'z': 3}
    out = [d.keys() & ['z', 'x', 'q'], ['y', 'y'] & d.keys(), d.keys() & (), d.items() & [('x', 1), ('y', 3)], d.keys() & {'x': 0}]
    out += [d.keys() - ['x'], ['x', 'w'] - d.keys(), d.keys() | ('w',)]
    out += [{'bad': [], 'good': 1}.items() & [('good', 1), 'x', ('good', 2), (1, 2, 3)]]
    return [sorted(one) for one in out]


def case_a_group_that_took_part():
    named = re.compile(r"""(?P<minus>-)?(?P<open>[(])? [0-9]{2} (?(open)[)]) (?(minus)-|x)""", re.VERBOSE)
    texts = ['12x', '(12)x', '(12x', '12)x', '-12-', '-(12)-', '-12x', '12-', 'open']
    return [[bool(named.fullmatch(t)) for t in texts], [bool(re.match(r'(a)?b(?(1)c)$', t)) for t in ('b', 'abc', 'ab', 'bc', 'babc')], bool(re.match(r'[(?(]+$', '(?('))]


def case_ord():
    out = [ord('A'), ord('é'), ord('😀'), ord(b'z'), [ord(n) - 48 for n in '0Z9']]
    for wrong in ('', 'ab', 1, b''):
        try:
            out.append(ord(wrong))
        except TypeError:
            out.append('no type')
    return out


def case_find_between():
    t = 'naïve//naïve'
    out = [t.find('n', 1), t.find('/', -7, -4), t.find('e', 5, 6), t.find('ï', None, 3), t.rfind('n', 0, 7), t.rfind('n', 0, 8)]
    out += [t.find('', 12), t.find('', 13), t.find('', 3, 2), t.find('n', True), t.count('n', 1), t.count('', 3, 2), t.count('', 10), t.count('ï', -99, 99), t.index('a', 2)]
    for act in (lambda: t.index('v', 0, 3), lambda: t.find('n', 'x')):
        try:
            act()
        except ValueError:
            out.append('no value')
        except TypeError:
            out.append('no type')
    return out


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


def case_percent_unknown():
    out = []
    for template in ('a%q', 'é%5.2q', '%é', '%s%y'):
        try:
            out.append(template % (1, 2))
        except ValueError as e:
            out.append(str(e))
    return out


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


def case_raise_with_a_cause():
    raise ValueError('x') from KeyError('y')


class Parted:
    def __floordiv__(self, other):
        return 1

    def __mod__(self, other):
        return 2

    def __divmod__(self, other):
        return 3


def case_not_lowered_is_divmod_of_an_object():
    return divmod(Parted(), 2)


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


def case_getitem_is_a_function():
    known = {1: 'a', 2: 'b'}
    of = known.__getitem__
    known[2] = 'c'
    counted = defaultdict(int)
    return [
        list(map(of, [2, 1, 2])), sorted([1, 0, 2], key=[5, 9, 1].__getitem__), 'abc'.__getitem__(-1),
        (1, 2, 3).__getitem__(-1), counted.__getitem__('x'), dict(counted),
    ]


def case_getitem_of_what_is_not_there():
    return {1: 2}.__getitem__(3)


def case_getitem_of_a_set():
    known = {1}
    return [known.__getitem__]


def case_getitem_takes_one_argument():
    return [1].__getitem__()


def case_special_name_that_a_list_has_not():
    return [1].__missing__()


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
    n = 1
    return f'{n=}'


def case_literals_of_a_text():
    out = []
    for text in ('[3,0]', '[3, 2, -1]', '[]', ' (1, 2)', '()', '(1,)', '(1)', "{'a': 1, 'b': [None, True, False]}", '{1, 2}', '{}', '-1.5', '+2', '1e3', '1e-3', '.5', '"a\\n\'b"', "'x' ", '1, 2', '1,', 'None', '[1,', 'foo', '[1 2]', '', 'Truex', '[1]]', '{1: 2, 3}', '07', '00', '-  3', '1,\n2', '(1,\n2)', '1\n', '[1,\n 2]\n\n', "'a\rb'", "'a\\0'", '[' * 201 + ']' * 201, '-foo', '+None', '-True', '[foo, 1', '{foo: 1}', '{1, foo}', '- [1]', 'foo ]', '1 2', '{[]: 0', '{[1], foo}', '{foo, [1]}', '{[]: foo}', '{foo: 1, []: 2}', '-' * 5000 + '0', '--1', '+-1', '[' + '-' * 5000):
        try:
            out.append(ast.literal_eval(text))
        except ValueError:
            out.append('ValueError')
        except SyntaxError:
            out.append('SyntaxError')
        except TypeError:
            out.append('TypeError')
    return out


def case_an_alias_goes_before_what_the_slice_defines():
    return [NOT_HERE, NOT_HERE is None]


def case_expressions_of_a_text():
    names = {'ids': [1, 2], 'shape': NO_SHAPE, 'word': 'a'}
    out = []
    for text in ("[('a', '=', word)]", "ids + [False]", "[('id', 'in', ids + [3] + ids)]", " ['|', ('a', '=', False),\n ('b', 'in', ids)] ", "(ids, word, {'k': ids})", "word + 'b'", "1 + 2", "[('k', '=', shape.KIND)]", "shape.KINDS + (word,)", "missing", "ids + 1", "[1, 2"):
        try:
            out.append(eval(text, names))
        except NameError:
            out.append('NameError')
        except TypeError:
            out.append('TypeError')
        except SyntaxError:
            out.append('SyntaxError')
    out.append(eval("word", {'word': 'global'}, {'word': 'local'}))
    return out


def case_defaults_of_a_nested_function():
    out, made = [], []
    for i in range(3):
        def of(n, i=i, seen=[i]):
            seen.append(n)
            return (i, list(seen))
        made.append(of)
        made.append(lambda n, twice=i * 2: n + twice)
    i = 9
    out.append([f(1) for f in made])
    out.append(made[0](2))
    out.append(made[0](3, i=7))
    # A default of a lambda reads what is outside of the function that makes it.
    value = 1
    def middle():
        return lambda saved=value: saved
    value = 2
    out.append(middle()())
    def late(n, *, limit=len(made), word='w'):
        return (n, limit, word)
    made.clear()
    out.append(late(1))
    out.append(late(1, limit=0))
    return out


def case_slices_with_a_step():
    values = list(range(7))
    out = [values[::2], values[1::2], values[::-1], values[5:1:-2], values[-2::-3], values[:2:-1], values[9:-9:-1], values[::9], values[2:2:-1], values[-99:99:3]]
    out += ['hello'[::-1], 'hello'[1:4:2], (1, 2, 3)[::-1], (1, 2, 3)[None:None:None], values[1:5:1], values[True:6:True + 1]]
    for bad in (lambda: values[::0], lambda: values[::'a'], lambda: 5[::2], lambda: 5[::0], lambda: values[::0][::'a']):
        try:
            bad()
        except ValueError:
            out.append('ValueError')
        except TypeError:
            out.append('TypeError')
    return out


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


def case_with_suppressed_errors():
    log = []
    with suppress(ValueError, KeyError) as nothing:
        log.append(nothing)
        int('none')
        log.append('never')
    with suppress(LookupError):
        {}['a']
    with suppress(ValueError):
        log.append('no error')
    try:
        with suppress(ValueError):
            raise TypeError('another one')
    except TypeError as e:
        log.append(str(e))
    try:
        with suppress():
            raise ValueError('none is named')
    except ValueError as e:
        log.append(str(e))
    held = suppress(IndexError)
    for _ in range(2):
        with held:
            log.append([][0])
    log.append((isinstance(held, suppress), isinstance(held, nullcontext), held == held))
    log.append((type(held) is suppress, type(held) is nullcontext, type(held).__name__))
    log.append((type(nullcontext()) is nullcontext, type(ExitStack()) is ExitStack, type(noted([], 'a')) is suppress))
    return log


def case_dates_that_are_none():
    out = []
    for text in ('today', "it's", '+1d', '=monday', '2024-02-30', '2024/02/01', ' 2024-02-01'):
        with suppress(ValueError):
            out.append(str(date.fromisoformat(text)))
            continue
        try:
            date.fromisoformat(text)
        except ValueError as e:
            out.append(str(e))
    return out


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


def case_str_splitlines():
    text = 'a\r\nb\n\rc\x0bd\x0ce\x1cf\x1dg\x1eh\x1fi\x85j\u2028k\u2029\n'
    return [text.splitlines(), text.splitlines(keepends=True), ''.splitlines(), '\n'.splitlines(True), 'x'.splitlines(), '\n\nx'.splitlines()]


def case_itertools_count():
    numbers, back = itertools.count(1), itertools.count(start=3, step=-2)
    named = [(word, next(numbers)) for word in ('a', 'b')]
    return named, next(numbers), [next(back) for _ in range(3)], list(zip(itertools.count(), 'xy')), list(itertools.islice(numbers, 2))


def case_re_sub_of_bytes():
    kept = '[^\u0009\u000A\u000D\u0020-\uD7FF\uE000-\uFFFD\U00010000-\U0010FFFF]'.encode()
    every = bytes(range(256))
    return [
        re.sub(kept, b'', every), re.sub(kept, b'', 'a\x00é\x1f€\x7f\U0001f600'.encode()), re.sub(b'[\xe0-\xff]', b'<\\g<0>>', every[220:240]),
        re.sub(b'a|\xe9', b'-', b'a\xe9ba', count=2), re.sub(b'.', b'x', b'a\n\xff'),
    ]


def case_re_sub_of_bytes_in_a_text():
    return re.sub(b'a', b'', 'a')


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
    told = [_logger.error('c %s', 2), _logger.exception('d'), _logger.critical('e')]
    return [_logger.info('a %s', 1), _logger.warning('b', exc_info=False), __name__, told]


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


def case_moments_as_text():
    out = []
    for day in (date(2024, 1, 1), date(2024, 12, 30), date(2021, 1, 3), date(2023, 1, 1), date(2020, 12, 31), date(2024, 2, 29), date(2017, 1, 1)):
        at = datetime.combine(day, time.min).replace(hour=day.day % 24, minute=5, microsecond=7)
        out.append(at.strftime('%Y %y %m %d %j %W %U %V %G %g %w %u %H %I %M %S %f %%'))
        out.append(day.strftime('%j %W %w %V %G %H:%M:%S'))
    return out + [datetime.combine(date(2024, 2, 29), time.max), datetime(2024, 1, 31).replace(month=3, second=9, tzinfo=None), datetime(2024, 1, 31).tzinfo]


def case_separators_are_spaces():
    return ['\x1c a\x1f'.strip(), '\x1da'.lstrip(), 'a\x1e'.rstrip(), 'a\x1cb'.split()]


def case_moments_read():
    out = []
    for text, how in [
        ('2024-02-29 23:05:07', '%Y-%m-%d %H:%M:%S'), ('2024-02-29', '%Y-%m-%d'), ('2024-2-9', '%Y-%m-%d'), ('2024-02-29 23:05', '%Y-%m-%d %H:%M'),
        ('20240111', '%Y%m%d'), ('2024111', '%Y%m%d'), ('2024101', '%Y%m%d'), ('2024-02-29  \t 1:5:7', '%Y-%m-%d %H:%M:%S'), ('2024-01- 5', '%Y-%m-%d'),
        ('2024-02-29t01', '%Y-%m-%dT%H'), ('12:30', '%H:%M'), ('2024-02-29 23:05:07 ', '%Y-%m-%d %H:%M:%S'), ('2024-02-30', '%Y-%m-%d'),
        ('2024-13-01', '%Y-%m-%d'), ('2024-02-29 23:05:07.5', '%Y-%m-%d %H:%M:%S'), ('x', '%Y'), ('', '%Y'), ('2024-01-01 00:00:61', '%Y-%m-%d %H:%M:%S'),
        ("it's", '%Y'), ('2024', '%Y '), ('2024 ', '%Y '), ('2024-01-32', '%Y-%m-%d'), ('24-01-01', '%Y-%m-%d'), ('2024\x1c01', '%Y %m'), ('2024\x1f 01', '%Y\x1d%m'),
    ]:
        try:
            out.append(datetime.strptime(text, how))
        except ValueError as e:
            out.append(str(e))
    return out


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


def signed(key, message, function=hashlib.sha256):
    return hmac.new(key, message, function).hexdigest()


def case_message_codes():
    # A key that is longer than a block is hashed first.
    return [signed(key, 'Grüße'.encode()) for key in (b'', b'key', b'k' * 64, b'k' * 65)] + [
        signed('é'.encode(), b''), hmac.new(b'key', msg=b'a', digestmod=hashlib.sha256).hexdigest(),
        2 * b'ab', b'ab' * -1,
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


class Level(enum.IntEnum):
    LOW = 0
    MIDDLE = enum.auto()
    HIGH = enum.auto()

    @cached_property
    def after(self):
        assert self is not Level.HIGH, 'the last'
        return Level(int(self) + 1)

    def shown(self):
        return f"{self.name}={self.value}"


class Shape:
    KIND = 'shape'
    KINDS = (KIND, 'other')
    made = []

    def __new__(cls, *args, strict: bool = False):
        if args and args[0] is None:
            return NO_SHAPE
        self = super().__new__(cls)
        object.__setattr__(self, '_sides', len(args))
        return self

    def __init__(self, *args, strict=False):
        self.__secret = args
        self.made.append(self.KIND)

    def __setattr__(self, name, value):
        if name == 'frozen':
            raise TypeError(f"no {name}")
        object.__setattr__(self, name, value)

    @property
    def sides(self):
        return self._sides

    @sides.setter
    def sides(self, value):
        self._sides = value + 0

    @property
    def secret(self):
        return self.__secret

    @classmethod
    def of(cls, count, **more):
        return cls(*range(count), **more)

    @staticmethod
    def names(first, *others):
        return [first, *others]

    def _describe(self):
        return ['shape', self.sides]

    def __eq__(self, other):
        if not isinstance(other, Shape):
            return NotImplemented
        return self.KIND == other.KIND and self.sides == other.sides

    def __hash__(self):
        return hash(self.KIND) ^ hash(self.sides)

    def __lt__(self, other):
        return self.sides < other.sides

    def __add__(self, other):
        if isinstance(other, Shape):
            return type(self).of(self.sides + other.sides)
        return NotImplemented

    def __radd__(self, other):
        return ['r', other, self.sides]

    def __invert__(self):
        return -self.sides

    def __bool__(self):
        return self.sides > 0

    def __len__(self):
        return self.sides

    def __iter__(self):
        yield self.KIND
        yield from range(self.sides)

    def __contains__(self, item):
        return item == self.sides

    def __repr__(self):
        return f"{self.__class__.__name__}({self.sides})"


class Named:
    KIND = 'named'

    def _describe(self):
        return ['named', *super()._describe()]

    def __getattr__(self, name):
        if name.startswith('no_'):
            raise AttributeError(name)
        return name.upper()


class Square(Named, Shape):
    KIND = Shape.KIND + ' of four'

    def _describe(self):
        return ['square', *super()._describe()]

    def __radd__(self, other):
        return 'first' if isinstance(other, Shape) else super().__radd__(other)

    def __str__(self):
        return 'square'


NO_SHAPE = Shape()


class Bag:
    """No special construction."""
    limit: int
    size = 2

    def __init__(self, items=(), level=Level.LOW, error=KeyError):
        self._items = {item: None for item in items}
        self.level = level
        self._error = error

    def __getitem__(self, key):
        if key not in self._items:
            raise self._error(key)
        return self._items[key]

    def __setitem__(self, key, value):
        self._items[key] = value

    def __delitem__(self, key):
        del self._items[key]

    def __len__(self):
        return len(self._items)

    def __call__(self, by, *, times=1):
        self.size += by * times
        return self.size

    def __iadd__(self, other):
        self._items[other] = 'added'
        return self


class Pairs:
    def keys(self):
        return ['x', 'y']

    def __getitem__(self, key):
        return key * 2


class Defaults:
    __unset = object()
    LIMIT = 3

    def given(self, value=__unset, limit=LIMIT, level=Level.HIGH):
        return [value is self.__unset, limit, level]

    again = given


class Comparable:
    def __init__(self, value):
        self.value = value

    def __eq__(self, other):
        if other is None:
            raise ValueError('no comparison')
        return self.value == other.value


def case_class_construction():
    a, b, c = Shape(1, 2), Shape.of(3), Square(1, 2, strict=True)
    return [
        a, b, c, str(c), str(a), f"{c} {c!r} {a}", '%s %r' % (c, c), Shape(None) is NO_SHAPE, a.secret, c.secret, Shape.names(1, 2), a.names(3), Square.of(1).KIND,
        isinstance(c, Shape), isinstance(c, Named), isinstance(a, (Named, int)), type(c) is Square, type(a) == type(b), c.__class__.__name__, Shape.KINDS, Shape.made[-1], Bag().size,
    ]


def case_class_attributes():
    a, bag = Shape(1, 2), Bag('ab')
    a.sides = 5
    a.note = 'x'
    bag.extra = [1]
    bag.extra += [2]
    bag.size += 1
    c = Square()
    return [
        a.sides, a.note, bag.extra, bag.size, Bag.size, bag(2), bag(1, times=3), bag.size, c.anything, hasattr(c, 'no_such'), hasattr(a, 'no_such'), getattr(a, 'no_such', 1), getattr(c, 'sides'),
        c._describe(), a._describe(), Shape._describe(c), list(map(Shape._describe, [a])), bag.level, bag.level.name, Defaults().given(), Defaults().again(None, level=1),
    ]


def case_class_attribute_that_is_refused():
    try:
        Shape().frozen = 1
    except TypeError as e:
        return [str(e), repr(e), isinstance(e, TypeError), isinstance(e, (ValueError, Exception)), isinstance(e, ValueError)]


def case_class_attribute_that_is_missing():
    return Shape().missing


def case_class_operators():
    a, b, c = Shape(1), Shape(1, 2), Square(1)
    bag = Bag('a')
    same = bag
    bag += 'b'
    return [
        a + b, a + c, c + a, 1 + a, [1] + c, ~b, a < b, b > a, a > b, sorted([b, a, Shape()]), bool(Shape()), bool(a), not a, len(b), list(b), 2 in b, 5 in b, a == Shape(7), a != b, a == 1, a != 1,
        a == c, {a: 1, b: 2, Shape(9): 3}, a in [b, Shape(3)], [a, 1] == [Shape(4), 1], (a,) == (b,), {a, Shape(5)} == {a}, bag is same, bag['b'], len(bag), max([a, b]), [*b], hash(a) == hash(Shape(8)),
    ]


def case_class_operator_without_an_answer():
    return Shape(1) + 1


def case_class_items():
    bag = Bag('abc')
    bag['d'] = 4
    del bag['a']
    try:
        bag['a']
    except KeyError:
        return [bag['b'], bag['d'], len(bag), bool(bag), bool(Bag())]


def case_class_error_given():
    return Bag(error=IndexError)['x']


def case_class_comparison_that_raises():
    try:
        return [Comparable(1)] == [None]
    except ValueError as e:
        return str(e)


def case_class_comparison_that_raises_and_is_not_caught():
    return [Comparable(1)] == [None]


def case_class_that_cannot_be_hashed():
    return {Comparable(1)}


def case_class_without_arguments():
    return Named(1)


def case_enumeration():
    low, high = Level.LOW, Level.HIGH
    return [
        low, str(high), f"{high}", low < high, high > 1, high == 2, high + 1, Level(1), Level(1) is Level.MIDDLE, low.after, low.after.after is high, high.shown(), Level.MIDDLE.value, bool(low), bool(high),
        [level.name for level in Level], list(Level), {level: level.value for level in Level if level != Level.LOW}, {2: 'x'}[high], isinstance(high, int), isinstance(high, Level), int(high), json.dumps([high]),
        max(low, high), sorted([high, low]), [10, 20, 30].index(20) == Level.MIDDLE, high is Level.HIGH, (Level.LOW, 0, 0) == (0, 0, 0),
    ]


def case_enumeration_without_the_value():
    return Level(7)


def case_enumeration_after_the_last():
    return Level.HIGH.after


def case_errors_as_values():
    def attempt(error):
        try:
            raise error
        except (KeyError, ValueError) as e:
            found = e
        except ZeroDivisionError as e:
            try:
                raise ValueError('other') from e
            except ValueError as e:
                found = e
        return found

    kept = attempt(ValueError('one'))
    return [str(kept), kept == kept, kept == ValueError('one'), str(attempt(ZeroDivisionError)), repr(attempt(KeyError)), isinstance(kept, ValueError), str(attempt(ValueError))]


def case_error_name_is_gone():
    try:
        raise ValueError
    except ValueError as e:
        pass
    return e


def case_imports_of_its_own():
    from datetime import date as day, timedelta
    def inner():
        return day(2024, 1, 1) + timedelta(days=1)
    return [inner(), day.max]


def case_type_of_values():
    d = {1: 2}
    return [
        type([]) is type([1]), type(1) is int, type(d.keys()) is type(d.items()), [].__class__ is list, type('').__name__, d.keys().__class__.__name__, types.MappingProxyType(d)[1],
        list(itertools.repeat('a', 3)), hash(1) == hash(1.0), hash('a') == hash('a'), hash((1, 'a')) == hash((1, 'a')),
    ]


class Positions:
    def __init__(self, mapping):
        self.mapping, self.values = mapping, []

    def __getitem__(self, key):
        self.values.append(self.mapping[key])
        return '%s'


def case_formats_an_object_with_items():
    given = Positions({'a': 1, 'b': 2})
    return ['x %(b)s y %(a)s %(b)s' % given, given.values]


def case_identifiers():
    ident = re.compile(r'^[a-z0-9_][a-z0-9_$\-]*$', re.I)
    return [
        [bool(ident.match(s)) for s in ('a-B', '-a', 'A$', 'a b', '9')], [s.isidentifier() for s in ('a', '_1', '1a', '', 'é', 'a-b', 'ª')], bool(re.compile('a.b', re.S | re.I).match('A\nb')), bool(re.compile('a.b').match('a\nb')),
        f"{binascii.crc32('account_move__line_ids'.encode()):08x}", f"{255:x} {-255:06x} {10:4x}|", list(itertools.starmap(max, [(1, 2), (4, 3)])),
    ]


HANDLERS = {'plain': None}
NAMES_SEEN = {'none'}


def handles(*names):
    NAMES_SEEN.update(names)

    def register(function):
        for name in names:
            HANDLERS[name] = function
        return function
    return register


def shouting(function):
    return lambda value: function(value).upper()


@handles('a', 'b')
def handle_some(value):
    return f"some {value}"


@handles(*[name * 2 for name in sorted(NAMES_SEEN)])
@shouting
def handle_double(value):
    return f"double {value}"


[handles(name)(functools.partial(shouting(handle_double))) for name in ('b2', 'c', 'd') if name > 'b2']
handles('partly')(functools.partial(HANDLERS.get, 'none'))


class Holding:
    part = functools.partial(str, 'ok')
    whole = shouting


def case_a_partial_function_is_not_bound():
    return [Holding.part(), Holding().part(), Holding.whole('a'.join)(['b', 'c'])]


def case_a_partial_function_twice_given():
    def named(**values):
        return values
    out = [functools.partial(named, x=1)(x=2)]
    for twice in (lambda: functools.partial(named)(**{'x': 1}, x=2), lambda: functools.partial(named, **{'x': 1}, x=2)):
        try:
            out.append(twice())
        except TypeError as e:
            out.append(str(e).split(') ')[-1])
    return out


def case_a_module_is_imported_before_its_function_is_called():
    return [hooks.touch(), registry.NAMES]


def case_a_partial_function():
    def told(a, b=2, *rest, **named):
        return [a, b, rest, named]
    part = functools.partial(told, 1, x=3, y=4)
    out = [part(), part(5, 6, y=7, z=8), functools.partial(part, 9)(), functools.partial(max, 2)(3), HANDLERS['c']('p'), HANDLERS['d']('q'), HANDLERS['partly']('r')]
    for wrong in (lambda: functools.partial(), lambda: functools.partial(1)):
        try:
            wrong()
        except TypeError as e:
            out.append(str(e).split('.')[-1])
    return out


def case_decorated_within():
    kept = []

    def keeps(name):
        def keep(function):
            kept.append([name, function(1)])
            return lambda value: [name, function(value)]
        return keep

    @keeps('outer')
    @keeps('inner')
    def twice(value):
        return value * 2
    return [kept, twice(4), functools.reduce(lambda a, b: a - b, [10, 1, 2]), functools.reduce(max, [], 3), dict(Pairs(), z=1), 'añb'.find('b'), 'ab'.find('c')]


def case_registered_at_import():
    return [sorted(HANDLERS), HANDLERS['a'](1), HANDLERS['aa'](2), handle_double('x'), handle_some('y'), HANDLERS['b'] is handle_some, sorted(NAMES_SEEN), next(zip([1], itertools.repeat(None)))]


def case_split_by_a_pattern():
    return [re.split('[,;]', '60,61;;7'), re.split('(,)|;', 'a,b;c'), re.split(',', 'a,b,c', maxsplit=1), re.split(',', ''), re.split('x*', 'axb'), re.compile(r'\\s').split('a b')]


def case_split_at_most():
    spaced = '  a b\x1cc  '
    return [
        'a.b.c'.split('.', True), 'a.b.c'.rsplit('.', False), 'a.b.c'.split('.', 1), 'a.b.c'.split('.', maxsplit=0), 'a.b.c'.split('.', -1), 'a.b.c'.rsplit('.', 1), 'abc'.rsplit('.', 1), ''.rsplit('.'),
        [spaced.split(None, n) for n in (-1, 0, 1, 2, 5)], [spaced.rsplit(None, n) for n in (-1, 0, 1, 2, 5)], spaced.rsplit(), '  '.split(None, 0),
    ]


def case_an_empty_match_before_characters():
    return [re.split('|a', 'a'), re.findall('|a', 'aba'), re.sub('|a', '-', 'ab'), re.split('(|a+)', 'aab'), re.findall('x*|b', 'abxb'), re.sub('', '-', 'éa'), re.findall('|(?<=a)b', 'ab'), len(re.sub('^', '', 'a' * 2000000))]


class Reflecting:
    def __init__(self, *args):
        self.args = args

    def __add__(self, other):
        return NotImplemented

    def __radd__(self, other):
        return 'reflected'

    def __sub__(self, other):
        return 'left'

    def __rsub__(self, other):
        return 'right'

    def __lt__(self, other):
        return NotImplemented

    def __gt__(self, other):
        return True


class ReflectingHeir(Reflecting):
    pass


class ReflectingOtherwise(Reflecting):
    def __radd__(self, other):
        return 'otherwise'

    def __rsub__(self, other):
        return 'otherwise'


class Odd:
    def __init__(self, given, *args):
        super().__init__(*args)
        self.given = given

    def __bool__(self):
        return self.given

    def __len__(self):
        return self.given

    def __hash__(self):
        return self.given


class Long:
    def __init__(self, size):
        self.size = size

    def __len__(self):
        return self.size


def case_class_operators_reflected():
    a, b, c = Reflecting(), ReflectingHeir(), ReflectingOtherwise()
    return [a + b, a + c, a - b, a - c, b - a, a < Reflecting(), a < b, 1 + a]


def case_class_operator_of_one_class():
    return Reflecting() + Reflecting()


def case_class_without_a_truth():
    return bool(Odd(1))


def case_class_without_a_length():
    return bool(Long(-1))


def case_class_with_a_length_that_is_none():
    return len(Long('a'))


def case_class_with_a_hash_that_is_none():
    return {Odd('a')}


def case_class_object_takes_nothing():
    return Odd(True, 1)


def case_class_results_that_fit():
    return [bool(Odd(True)), hash(Odd(True)), len(Long(True)), bool(Long(0))]


def case_error_name_is_gone_after_a_break():
    for _ in [1]:
        try:
            raise ValueError
        except ValueError as e:
            break
    return e


def case_import_of_another_function():
    def inner():
        from datetime import date as sorted
        return sorted(2024, 1, 1)
    return [inner(), sorted([2, 1])]


def case_class_comparison_that_raises_before_a_call():
    def careful():
        try:
            return 'fine'
        except ValueError:
            return 'caught what is not its own'
    same = [Comparable(1)] == [None]
    try:
        return careful()
    except ValueError:
        return 'caught what came before'


def case_repeats_without_making_them():
    return next(iter(itertools.repeat('x', 10 ** 15)))


class Rebinding:
    LIMIT = 1
    first = [LIMIT]

    def again(self):
        return self.LIMIT
    LIMIT = 2


class Late(enum.IntEnum):
    A = 10
    B = 1
    C = enum.auto()


class Countdown:
    def __init__(self, start):
        self.left = start

    def __iter__(self):
        return self

    def __next__(self):
        if not self.left:
            raise StopIteration
        self.left -= 1
        return self.left


class Meddling:
    def __init__(self, items):
        self.items = items

    def __repr__(self):
        self.items.clear()
        return 'gone'

    def __eq__(self, other):
        self.items.append(other)
        return True


class LikeOne:
    def __init__(self, like):
        self.like = like

    def __eq__(self, other):
        return other == self.like

    def __hash__(self):
        return hash(self.like)


def case_class_rebound_and_late():
    count = Countdown(3)
    items = []
    items.extend([1, Meddling(items), 2])
    twice = []
    twice.append(Meddling(twice))
    return [Rebinding().again(), Late.C, [next(count), list(count), list(count)], repr(items), items, twice == [5], len(twice), {LikeOne(1): 'v'}[1], {LikeOne('a'): 'w'}['a'], {LikeOne((1, 'a')): 'x'}[(1, 'a')], {1: 2}[LikeOne(1)]]


def case_class_failure_stops_what_follows():
    events = []
    try:
        [Comparable(1)] == [None]
        events.append('after')
    except ValueError:
        events.append('caught')
    try:
        events.append(None in [Comparable(1)])
    except ValueError:
        events.append('caught again')
    return events


def outer_and_own():
    sorted = lambda: 'outer'

    def inner():
        from calendar import isleap as sorted
        return sorted(2024)
    return [inner(), sorted()]


def case_import_before_what_is_around():
    return outer_and_own()


def import_for_what_is_around():
    leap = lambda year: 'outer'

    def inner():
        nonlocal leap
        from calendar import isleap as leap
    inner()
    return leap(2024)


def case_not_lowered_is_an_import_for_what_is_around():
    return import_for_what_is_around()


class NoLongerIterable(Countdown):
    __iter__ = None


class NoNext:
    __next__ = None

    def __iter__(self):
        return self


def case_iteration_taken_back():
    endless = NoNext()
    taken = NoLongerIterable(1)
    return [NoLongerIterable.__iter__, isinstance(taken, Iterable), isinstance(Countdown(1), Iterable), iter(endless) is not None]


def with_tuple_defaults(given, among=(1, 'a', (None, -2)), *, also=(True,)):
    return [given in among, among[2], also]


def default_itself(value=(1, (-2,))):
    return value


def case_tuple_defaults():
    return [default_itself() is default_itself(), default_itself((3,)), with_tuple_defaults('a'), with_tuple_defaults(5, (5, 0, 0), also=())]


def case_not_lowered_is_an_import_that_may_not_happen():
    if LIMITS['low'] > 1:
        from calendar import isleap as leap
    return leap(2024)


def import_within(given):
    if isinstance(given, int):
        from calendar import isleap as leap
        return [leap(year) for year in (given, given + 4)] + [(lambda: leap(given + 1))()]
    for part in given:
        from calendar import isleap
        given = isleap(part)
    return given


def case_import_within_a_statement():
    return [import_within(2024), import_within([2023, 2100]), import_within([])]


def case_not_lowered_is_an_import_read_by_another_branch():
    if LIMITS['low'] > 1:
        from calendar import isleap as leap
        found = leap(2024)
    else:
        found = leap(2023)
    return found


ORDER = re.compile(r'''
    ^
    (\s*                              # a part, ( or [ in a comment
        (?P<field>[a-z0-9_]+)
        (\s+(?P<direction>desc|asc))?
        (\s+(?P<nulls>nulls\ first|nulls\ last))?
        \s*
        (,|$)
    )+
    (?<!,)
    $
''', re.IGNORECASE | re.VERBOSE)


def case_verbose_patterns():
    spaced = re.compile('[ #]x \\#  # the end\n y', re.X)
    comments = re.compile('(?# note\\n:ignored)a {1,2}  # not (?# this\n b\\{ 1', re.X)
    return [
        [bool(comments.fullmatch(s)) for s in ('aab{1', 'ignoredab{1', 'ab{1')],
        [m and [m['field'], m['direction'], m['nulls']] for m in map(ORDER.match, ('a, B desc', 'a desc nulls last', 'a,', 'a b', 'a nulls  last', ''))],
        [bool(spaced.fullmatch(s)) for s in (' x#y', '#x#y', 'x#y', ' x #y')],
    ]


def case_functions_of_operators():
    pairs = [(1, 1), (1, 2), (2, 1)]
    return [
        [list(itertools.starmap(f, pairs)) for f in (operator.lt, operator.le, operator.gt, operator.ge, operator.eq, operator.ne, operator.add, operator.sub, operator.mul)],
        sorted(functools.reduce(operator.and_, [{1, 2, 3}, {2, 3}, {3, 4}])), operator.or_(1, 4), operator.is_(None, None), operator.is_not(None, None),
        list(map(operator.is_, [None, 1], [None, None])),
    ]


class Answering:
    def __call__(self):
        return 1


def case_what_can_be_called():
    return [callable(x) for x in (len, str, Answering, Answering(), Countdown(1), ValueError, lambda: 1, case_verbose_patterns, 1, 'a', None, [], date.today)]


def case_bytes():
    return [isinstance(x, bytes) for x in ('a', 'a'.encode(), None)]


def case_several_from_one_iterator():
    asked = []

    def ask(n):
        asked.append(n)
        return n

    items = map(ask, range(5))
    first, second = itertools.tee(items)
    seen = [next(first), next(first), next(second), list(asked)]
    first, third = itertools.tee(first)
    return [seen, list(third), list(asked), next(first), list(second), list(first), len(itertools.tee([1], 3))]


def case_a_tee_is_asked_while_it_asks():
    def ask(n):
        if n == 0:
            try:
                next(second)
            except RuntimeError as e:
                seen.append(str(e))
        return n

    seen = []
    first, second = itertools.tee(map(ask, [0, 1]))
    return [next(first), list(first), list(second), seen]


def case_a_tee_that_is_far_ahead():
    first, second = itertools.tee(range(200000))
    total = sum(first)
    return [total, next(second), next(second)]


def case_no_first_items_after_an_error():
    items = map(int, ['bad', '7'])
    some = itertools.islice(items, 2)
    try:
        next(some)
    except ValueError:
        return [list(some), list(items)]


def case_the_first_items():
    items = iter(range(6))
    some = itertools.islice(items, 2)
    return [list(some), next(items), list(some), list(itertools.islice(items, 0)), list(itertools.islice(items, 9)), list(items)]


def case_escaped_patterns():
    text = 'a.b c\nd#e-f&g~h[i]j{k}\\l%_"\'/<>=!,;:@`é\t'
    return [re.escape(text), bool(re.compile(re.escape(text), re.S).fullmatch(text)), bool(re.compile(re.escape('a.b')).match('axb'))]


def case_json_that_is_read():
    text = '{"b": [1, 2.5, -3, 1e2, true, false, null], "a": {"é\\u00e9\\n": "x"}, "b2": [], "z": {}, "big": 9223372036854775807, "f": [0.1, 1.2999999999999998, 5e-324, 2.2250738585072011e-308, 123456789012345680.5, 8.41e21, 0.0, 0, -0.0, -1e-999], "text": "-0 12345678901234567890 \\\\\\" 99999999999999999999"}'
    return [json.loads(text), json.loads(' "x" '), json.loads('7'), type(json.loads('1.0')) is float, list(json.loads('{"b": 1, "a": 2, "b": 3}').items())]


def case_not_lowered_is_an_integer_that_json_has_beyond_64_bits():
    return json.loads('9223372036854775808')


def case_json_with_a_default():
    def shown(value):
        return [str(value)] if isinstance(value, date) else sorted(value)

    return [json.dumps({'a': date(2024, 1, 2), 'b': [{3, 1}]}, default=shown), json.loads(json.dumps(['é', None], ensure_ascii=False, default=None))]


def case_json_of_what_changes_meanwhile():
    def shown(value):
        items.append(1)
        named['c'] = 3
        return value.isoformat()

    items, named = [date(2024, 1, 2)], {'a': date(2024, 1, 3), 'b': 2}
    return [json.dumps(items, default=shown), json.dumps(named, default=shown), len(items), len(named)]


def case_json_without_an_end():
    out = []
    for value in ({1}, date(2024, 1, 2)):
        try:
            json.dumps([value], default=lambda x: x)
        except ValueError as e:
            out.append(str(e))
    return out


def case_deep_copies():
    inner = [1, {'a': (2, [3])}]
    given = {'x': inner, 'y': inner, 'z': defaultdict(list)}
    other = copy.deepcopy(given)
    other['x'].append(4)
    other['x'][1]['a'][1].append(5)
    other['z'][1].append(6)
    return [given['x'], dict(given['z']), other['x'], dict(other['z']), other['x'] is other['y'], other['x'] is inner]


def case_deep_copies_of_tuples():
    plain, open_ = (1, ('a',)), ([1],)
    loop = ([],)
    loop[0].append(loop)
    first, second, third, looped = copy.deepcopy([plain, open_, open_, loop])
    return [first is plain, second is open_, second is third, second, looped[0][0] is looped, looped is loop]


def case_names_of_functions():
    some = [case_deep_copies, len]
    return [[f.__name__ for f in some], (lambda: 1).__name__, Answering().__call__.__name__, 'abc'.upper.__name__]


def case_datetime_from_iso():
    return [str(datetime.fromisoformat(s)) for s in ('2024-02-29 01:02:03', '2024-02-29T01:02:03.5', '2024-02-29')]


def case_spans_of_time():
    second, day = timedelta(seconds=1), timedelta(days=1)
    at = datetime(2024, 2, 29, 23, 59, 59, 5)
    spans = [timedelta(hours=-25), timedelta(days=1, minutes=90, microseconds=7), timedelta(weeks=1, milliseconds=1500), day - second, second * 100000, -second, timedelta(0), timedelta(days=-2)]
    return [
        [[str(s), repr(s), s.days, s.seconds, s.microseconds, s.total_seconds(), bool(s)] for s in spans],
        [at + second, at - day - second, second + at, at - datetime(2023, 1, 1), at + relativedelta(years=1), at - relativedelta(months=1, day=31)],
        [date(2024, 3, 1) + timedelta(hours=25), date(2024, 3, 1) - timedelta(hours=25), date(2024, 3, 1) - second],
        second < day, second == timedelta(microseconds=1000000), {second: 1}[timedelta(milliseconds=1000)],
    ]


def case_a_span_without_an_opposite():
    out = [str(-timedelta(days=999999999))]
    try:
        out.append(-timedelta(days=999999999, microseconds=1))
    except OverflowError:
        out.append('none')
    return out


def case_a_time_after_the_last():
    try:
        return datetime(9999, 12, 31, 23, 59, 59) + timedelta(seconds=1)
    except OverflowError as e:
        return str(e)


def case_not_lowered_is_a_zero_of_json_with_a_sign():
    return json.loads('[-0]')


def case_not_lowered_is_a_digit_after_the_number_of_a_group():
    return bool(re.compile('(a)\\1 # twice\n1', re.X).match('aa1'))


def case_not_lowered_is_a_large_integer_of_json():
    return json.loads('{"a": 123456789012345678901234567890}')


def case_not_lowered_is_a_space_in_a_repetition():
    return bool(re.compile('a{1, 2}', re.X).match('a'))


def case_not_lowered_is_a_group_with_its_own_spaces():
    return bool(re.compile('(?-x:a b)', re.X).match('a b'))


def case_not_lowered_is_a_span_of_centuries_in_seconds():
    return timedelta(microseconds=-9223372036854775807 - 1).total_seconds()


class Tree(dict):
    """A dictionary with something of its own, as Odoo's trees of triggers."""
    __slots__ = ['root']

    def __init__(self, root=(), *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.root = root

    def __bool__(self):
        return bool(self.root or len(self))

    def increase(self, key):
        try:
            return self[key]
        except KeyError:
            subtree = self[key] = Tree()
            return subtree


def case_a_class_that_is_a_dictionary():
    tree = Tree()
    empty = bool(tree)
    tree.increase('a').increase('b').root = [1]
    tree.increase('a').increase('c')
    again = tree.increase('a') is tree['a']
    inner = tree['a']
    return [
        empty, bool(tree), again, len(tree), len(inner), sorted(inner), 'b' in inner, 'x' in inner,
        inner['b'].root, [bool(sub) for sub in inner.values()], inner.get('x', 0),
        sorted(key for key, _ in inner.items()), Tree([2], {'k': 1})['k'], Tree([2]).root,
    ]


def case_a_queue_is_taken_from_at_its_start():
    queue = deque()
    empty = bool(queue)
    queue.append(1)
    queue.append(2)
    queue.append(3)
    first = queue.popleft()
    return [empty, first, len(queue), list(queue), bool(queue), list(deque([4, 5]))]


def case_a_text_is_parted_at_a_separator():
    return [
        'a@b@c'.partition('@'), 'a@b@c'.rpartition('@'), 'abc'.partition('@'), 'abc'.rpartition('@'),
        'a--b'.partition('--'), '@'.rpartition('@'),
    ]


def case_a_text_that_is_not_ascii_cannot_be_written_as_ascii():
    out = ['plain'.encode('ascii')]
    for text in ('na\u00efve', ''):
        try:
            out.append(text.encode('ascii'))
        except UnicodeEncodeError as e:
            out.append(str(e))
    try:
        '\u00e9'.encode('ascii')
    except ValueError:
        out.append('a ValueError too')
    return out


def case_an_except_without_a_class_catches_all():
    out = []
    for failing in (lambda: {}['a'], lambda: 1 / 0, lambda: int('x'), lambda: 3):
        try:
            out.append(failing())
        except:
            out.append('caught')
    return out


class Titled:
    def __init__(self, name, kind):
        self.name = name
        self.kind = kind

    shown = property(operator.attrgetter('name'))
    _kind = property(operator.attrgetter('kind'))


def case_a_property_that_reads_an_attribute():
    one = Titled('a', 3)
    one.name = 'b'
    return [one.shown, one._kind, getattr(one, 'shown'), hasattr(one, 'shown')]


def case_a_replacement_names_what_was_matched():
    return [
        re.sub(r'[\\"]', r'\\\g<0>', 'a"b\\c'),
        re.sub(r'(a)(b)?', r'[\1|\2|\g<1>]', 'ab a'),
        re.sub(r'(?P<x>\d+)', r'<\g<x>>\n', '1 22'),
        re.compile(r'x').sub(r'\\', 'axb'),
    ]


def case_midnight_is_the_least_time_of_day():
    return datetime.combine(date(2024, 2, 29), datetime.min.time())


def told(run):
    """What a call gives, or the kind of error and what it says."""
    try:
        return run()
    except (re.error, IndexError, TypeError, ValueError) as e:
        kinds = [('re', re.error), ('IndexError', IndexError), ('TypeError', TypeError), ('UnicodeEncodeError', UnicodeEncodeError)]
        kind = next((name for name, kind in kinds if isinstance(e, kind)), 'ValueError')
        return [kind, str(e).partition(' at position')[0]]


def case_a_replacement_is_read_as_python_reads_it():
    def by(template, text='ab'):
        return told(lambda: re.sub(r'(a)(?P<n>b)?', template, text))

    return [
        by(r'\2'), by(r'\3'), by(r'\10'), by(r'\g<1'), by(r'\g<1x>'), by(r'\g<-1>'), by(r'\g<+1>'), by(r'\g< 1>'),
        by(r'\g<>'), by(r'\g<a b>'), by(r'\g<nope>'), by(r'\g<01>'), by(r'\g<2>'), by(r'\g<3>'), by(r'\g'), by(r'\q'),
        by(r'\0'), by(r'\01'), by(r'\012'), by(r'\101'), by(r'\1011'), by(r'\777'), by(r'\08'), by(r'\a\b\f\v\n\r\t'),
        by(r'x\\'), by('\\'), by(r'\.\1'), by(r'\q', 'xyz'), by(r'\g<n>', 'a'),
    ]


class Doubling(dict):
    def __missing__(self, key):
        return key * 2


class Plain(dict):
    pass


def case_a_dictionary_class_is_a_dictionary_in_all_it_does():
    doubling = Doubling(a=1)
    plain = Plain(a=1)
    plain.__init__(b=2)
    plain.__init__({'c': 3}, a=4)
    return [
        doubling[3], doubling['a'], doubling.get(3), 3 in doubling, len(doubling),
        'x' in plain, plain, sorted(plain.items()),
        Plain(a=1) == {'a': 1}, {'a': 1} == Plain(a=1), Plain(a=1) == Plain(a=1), Plain(a=1) != Plain(a=2),
        Plain(a=1) == Doubling(a=1), Plain() == [], Plain() == 0,
        told(lambda: Plain.__getitem__(Plain(a=1)))[0], told(lambda: Plain().__contains__())[0],
        told(lambda: Plain().__len__(1))[0], told(lambda: Plain().__iter__(1))[0], told(lambda: Plain().__delitem__())[0],
        told(lambda: Plain().__init__(1, 2))[0],
    ]


def case_arguments_are_checked_before_anything_is_done():
    queue = deque([1, 2])
    taken = told(lambda: queue.popleft(1))
    return [
        taken[0], list(queue),
        told(lambda: 'h\u00e9\u00e9'.encode('ascii')), told(lambda: 'h\u00e9 \u00e9'.encode('ascii')),
        told(lambda: 'a'.encode('ascii', 5)), told(lambda: 'a'.encode(5)), told(lambda: 'a'.encode('ascii', 'x', 3))[0],
        told(lambda: 'a'.encode('ascii', '\0')), told(lambda: 'a'.encode('utf-8', '\0')),
        told(lambda: 'a b'.partition(sep=' '))[0], told(lambda: 'a'.partition(1)), told(lambda: 'a'.rpartition())[0],
        told(lambda: datetime.min.time(1))[0],
    ]


def case_the_least_time_of_day_is_shown_as_a_time():
    return [repr(datetime.min.time()), str(datetime.min.time()), repr(time.min), str(time.max), repr(time.max)]


class Headed:
    @property
    def title(self):
        return 'text'

    shown = property(operator.attrgetter('title'))


def case_a_property_reads_another_property():
    return Headed().shown


def case_not_lowered_is_the_class_of_an_error():
    try:
        int('x')
    except ValueError as e:
        return type(e).__name__


def case_not_lowered_is_asking_whether_a_list_is_a_queue():
    return isinstance(deque(), deque)


class Renamed:
    def __init__(self):
        self.name = 'n'

    shown = property(reads('name'))


def case_a_property_is_known_by_what_its_names_mean():
    return Renamed().shown


def case_a_dictionary_that_holds_itself_is_equal_to_itself():
    holding = Plain()
    holding['self'] = holding
    plain = {}
    plain['self'] = plain
    return [holding == holding, plain == plain, Plain(a=holding) == Plain(a=holding), Doubling(a=None)['a']]


def case_encode_checks_each_argument_in_its_turn():
    return [told(lambda: 'x'.encode('utf-8\0', 1)), told(lambda: 'x'.encode(1, '\0')), told(lambda: 'x'.encode('utf-8', '\0'))]


def local_reader(name):
    return lambda obj: 'local'


class Shadowing:
    reads = local_reader
    name = 'n'
    shown = property(reads('name'))


def case_not_lowered_is_a_getter_that_the_class_renamed():
    return Shadowing().shown


def scrambled(state):
    """The next of a row of numbers that look random and are not."""
    return (state * 1103515245 + 12345) % 2147483648


def case_a_set_of_integers_is_in_the_order_of_cpython():
    out = [list({855, 856, 860, 861}), list(set([861, 860, 856, 855])), list({1, 2, 7, 15, 23}), list({5, x} if (x := 13) else ())]
    state = 20261225
    sets = [set(), set()]
    for step in range(900):
        state = scrambled(state)
        which = sets[state // 16 % len(sets)]
        other = sets[state // 512 % len(sets)]
        span = (20, 300, 5000, 1099511627776)[state // 8192 % 4]
        value = state // 8 * 977 % span - span // 8
        kind = state // 131072 % 24
        if kind < 11:
            which.add(value)
        elif kind < 14:
            which.discard(value)
        elif kind == 14 and which:
            which.remove(list(which)[state // 32 % len(which)])
        elif kind == 15:
            sets.append(set(which))
        elif kind == 16:
            sets.append(which | other)
        elif kind == 17:
            sets.append(which & other)
        elif kind == 18:
            sets.append(which - other)
        elif kind == 19:
            sets.append(which ^ other)
        elif kind == 20:
            which |= other
        elif kind == 21:
            which -= other
        elif kind == 22:
            sets.append({item for item in other if item % 3})
        else:
            sets.append(which.union(other, [value, value + 1]).difference([value]))
        if step % 37 == 0:
            out.append([list(one)[:12] for one in sets[-4:]])
    out.append([sum(position * item for position, item in enumerate(one)) % 9973 for one in sets])
    return out


def case_a_set_takes_other_things_in_as_cpython_does():
    numbers = {index * 7: index for index in range(9)}
    one = set(numbers)
    two = set()
    two.update(numbers)
    three = set([index * 7 for index in range(9)])
    four = frozenset(three) | {100, 200}
    five = three.intersection([35, 0, 999, 7], {0, 7, 35, 49})
    six = three.difference({0: 1}, (7, 14))
    seven = set(three)
    seven ^= {7, 14, 1000}
    eight = set(three)
    eight &= {56, 0, 7, 21, 5}
    nine = {True, 1.0, 0, 2.0, 3}
    return [list(one), list(two), list(three), list(four), list(five), list(six), list(seven), list(eight), list(nine), list(three.copy()), list(three | three), list(three & three)]


def case_a_set_is_tidied_after_items_are_taken_out_one_by_one():
    numbers = set([32] + list(range(20)))
    less = numbers.difference(list(range(18)))
    less.add(40)
    less.add(8)
    growing = {1}
    growing.update(map(lambda item: item + len(growing), [10, 20]))
    try:
        {1}.issubset([1], unexpected=True)
        refused = False
    except TypeError:
        refused = True
    words = {'b': 1}
    return [list(less), sorted(growing), refused, list({1, 2, 3}.difference(words, [2])), list(set(range(40)).difference({5: 0, 6: 0}))]


class Rank(enum.IntEnum):
    ONE = 1
    TWO = 2


def case_a_member_of_an_enumeration_is_its_number_in_a_set():
    numbers = {1, 2, 3}
    numbers.remove(Rank.ONE)
    numbers.add(Rank.TWO)
    numbers.discard(Rank.TWO)
    words = set(['a', 'b', 'c'])
    words ^= set(['b', 'd'])
    return [list(numbers), list({1, 2}.difference([Rank.ONE])), sorted(words), len({Rank.ONE, 1, True})]


def case_a_markup_escapes_what_it_takes_in():
    safe = Markup('<i>%s</i>') % '<b>'
    return [
        safe, escape('a & "b"'), escape(safe) == safe, Markup('<p>%s %s %d%%</p>') % ('<', safe, 3),
        Markup('%(a)s') % {'a': "'"}, safe + '<', '<' + safe, Markup(', ').join(['<', safe]),
        Markup('{} {x}').format('<', x=safe), str(safe), isinstance(safe, str), isinstance(safe, Markup),
        isinstance('a', Markup), Markup(' <p> ').strip(), safe == '<i>&lt;b&gt;</i>', bool(Markup('')), len(safe),
        escape(3), escape(None), Markup(5), {safe: 1}['<i>&lt;b&gt;</i>'], Markup('a-b').replace('-', '>'),
        Markup('a,b').split(','), '&' in safe, Markup(),
    ]


def case_what_message_posting_reads_of_python():
    return [
        datetime.min, datetime.min.time() == time.min, datetime.min < datetime(2024, 1, 1), max(datetime.min, datetime(2024, 1, 1)),
        textwrap.shorten('  a short   text ', width=30), textwrap.shorten('fits', 10),
        b'bytes', len(b'bytes'), b'a' + b'b', b'' or 'empty', b'caf\xc3\xa9'.decode(), b'a'.decode('utf-8'),
    ]


def case_a_text_of_an_address_is_read():
    return [
        unquote_plus('a+b%20c'), unquote_plus('%C3%a9+%2B'), unquote_plus('100% %zz %4'), unquote_plus('%ff\u00e9%C3'),
        unquote_plus(''), escape_silent(None), escape_silent('<'), escape_silent(Markup('<')), escape_silent(0),
    ]


def case_not_lowered_is_a_text_that_shorten_cuts():
    return textwrap.shorten('a text that is far too long for it', width=12)


def _the_same_bytes(given=b'distinct bytes'):
    return given


def case_a_markup_is_repeated_and_joins_what_is_no_text():
    midnight = datetime.min.time()
    return [
        Markup('a') * 2, 2 * Markup('<'), Markup(', ').join([1, None, '<']), Markup('{} {{!}}').format('<'),
        midnight.hour, midnight.minute, midnight.second, midnight.microsecond,
        _the_same_bytes() is _the_same_bytes(), textwrap.shorten('a  b', width=20, placeholder='...'),
        Markup('%%r %s') % '<',
    ]


def case_not_lowered_is_a_repr_that_a_markup_shows_by_a_name():
    return Markup('%(v)r') % {'v': 'a'}


def case_not_lowered_is_a_field_that_a_markup_formats():
    return Markup('{!r}').format('<')


def case_next_gives_a_new_list_when_nothing_is_found():
    found = []
    for wanted in (5, 6):
        key, items = next(((n, [n]) for n in (1, 2) if n == wanted), (False, []))
        items.append(wanted)
        found.append((key, items))
    return [found, next((n for n in () if n), [1, (2, [])]), next(iter(()), (1, 2))]


def case_chain_goes_through_one_iterable_after_another():
    asked = []

    def numbers(name, upto):
        asked.append(name)
        return range(upto)

    lazy = itertools.chain.from_iterable(map(numbers, ('a', 'b'), (2, 1)))
    first = next(lazy)
    seen = list(asked)
    return [
        first, seen, list(lazy), asked, list(itertools.chain([1], (2, 3), 'ab', {})), list(itertools.chain()),
        list(itertools.chain.from_iterable([(1, (2,)), [], 'c'])), next(itertools.chain([], [], [7])),
    ]


def case_chain_of_what_is_no_iterable():
    return list(itertools.chain([1], 2))


def the_same_bytes_again():
    return b'bytes of an expression'


def nothing_found():
    return next((n for n in () if n), ((1, 2), 'a'))


def case_a_chain_that_ended_stays_at_its_end():
    right = []
    ended = itertools.chain.from_iterable(zip([1, 2], right))
    first = next(ended, None)
    right.append(9)
    failed = itertools.chain([1], 0, [2])
    seen = [next(failed)]
    try:
        next(failed)
    except TypeError:
        seen.append('no iterable')
    return [
        first, next(ended, None), seen, next(failed, 'ended'),
        the_same_bytes_again() is the_same_bytes_again(), nothing_found() is nothing_found(),
    ]


def case_chain_takes_its_iterable_by_position():
    return list(itertools.chain.from_iterable(iterable=[[1]]))


def case_a_set_of_texts_is_in_the_order_of_cpython_without_randomness():
    # Sets that are made when the code runs. What CPython's compiler makes of a
    # display of constant texts depends on how the code was compiled and loaded.
    fields = ['payment_state', 'amount_untaxed', 'checked', 'currency_id', 'date', 'invoice_origin', 'state', 'name']
    names = set(fields)
    grown = set()
    for n in range(40):
        grown.add('field_%d' % n)
        if n % 7 == 3:
            grown.discard('field_%d' % (n - 2))
    wide = set(['caf\u00e9', '\u20ac', 'plain', '', 'sn\U0001F600w'])
    mixed = set([1, 'one', 2, 'two', 3.0, True])
    other = set(['date', 'state', 'other'])
    return [
        list(names), list(grown), list(wide), list(mixed), list(names & other), list(names | set(['ref', 'user_id'])),
        list(names - set(['checked'])), [n for n in frozenset(['b', 'a', 'c'])], list({n for n in fields if 'a' in n}),
        list({'a': 1, 'b': 2}.keys() & set(['b', 'a', 'z'])),
    ]


def case_a_method_of_what_another_module_has():
    return [hooks.PAIR.findall('a=1 b=2 c'), reaches('x=3').group(2), reaches('x')]


def reaches(text):
    from hooks import PAIR
    return PAIR.search(text)


def case_next_with_a_default_that_is_computed():
    seen, items = [], [1, 2]
    def other(value):
        seen.append(value)
        items.append(value)
        return [value]
    found = [next((n for n in items if n == wanted), other(wanted)) for wanted in (2, 7)]
    none = None
    try:
        next((n for n in none), other(9))
    except TypeError as e:
        seen.append(str(e))
    return [found, seen, items, next((n for n in seen if n == 'no'), items[0] + 1)]


def case_next_with_an_empty_dictionary():
    found = [next((d for d in ({'a': 1}, {}) if d.get(key)), {}) for key in 'ab']
    found[1]['c'] = 2
    return found + [next((d for d in ()), {})]


def case_match_sequences():
    def kind(v):
        a = rest = 'kept'
        match v:
            case []:
                return 'empty'
            case [1, a]:
                found = 'one and'
            case [a, 9] | [9, a]:
                found = 'beside nine'
            case ('x' as a, *rest) if not rest:
                found = 'an x'
            case [a]:
                found = 'one'
            case [a, *rest, 3]:
                found = 'to three'
            case [[a, _], *_]:
                found = 'nested'
            case a if a == 'ab':
                found = 'a text'
            case _:
                found = 'else'
        return [found, a, rest]
    given = [[], (), [1, 2], (4, 9), [9, 5], (7,), [None], [1, 2, 3], (0, 3), [[1, 2]], [[1, 2], 5], 'ab', '', b'ab', {}, {1}, None, [1, 2, 4]]
    return [kind(v) for v in given]


def case_match_binds_when_all_of_it_fits():
    a = 'before'
    match [1, 2]:
        case [a, 3]:
            pass
        case [_, b]:
            return [a, b]


class Report:
    def __init__(self, name):
        self.name = name

    def title(self, mark=''):
        return self.name.replace('/', '_') + mark

    def fails(self):
        raise ValueError(self.name)


def case_calls_and_remainders_of_a_text():
    names = {'word': 'a-b', 'twice': lambda text='x', n=2: text * n, 'report': Report('INV/1')}
    # What only a text names is not compiled, so they are named here too.
    out = [names['report'].title()]
    if not out:
        names['report'].fails()
    for text in ("(report.title())", "report.title(word)", "twice(word)", "twice(report.name, 3)", "report.title(report.title()) + word", "twice()", "'%s: %s' % (word, 1)", "'%s' % (word) + '!'", "'n' + '%d' % 5", "7 % 4 + 1", "twice(twice)", "missing(1)", "report.nope()", "report.fails()", "1 + twice(1", "word()", "twice (word)", "report .title ( word ) + word", "twice()\n(1)", "(twice\n(word))"):
        try:
            out.append(eval(text, names))
        except NameError:
            out.append('NameError')
        except AttributeError:
            out.append('AttributeError')
        except TypeError:
            out.append('TypeError')
        except ValueError:
            out.append('ValueError')
        except SyntaxError:
            out.append('SyntaxError')
    for text in ('foo()', 'foo (1)', "'%s' % 1", 'foo(1).bar'):
        try:
            out.append(ast.literal_eval(text))
        except ValueError:
            out.append('ValueError')
    return out


def case_choices_and_items_of_a_text():
    names = {'no': '', 'word': 'a-b', 'none': None, 'ctx': {'one': Report('INV/1'), 2: [3, [4, 5]]}, 'report': Report(''), 'fails': Report('x')}
    # What only a text names is not compiled, so they are named here too.
    out = [names['report'].title()]
    if out[0]:
        names['fails'].fails()
    for text in ("report.name or 'n/a'", "(no or none or word)", "no or none", "word and no", "word and none or 7", "no and missing", "word or missing", "missing or word", "not no", "not not word", "not no and word", "no or not word", "not no + word", "ctx['one'].name or word", "ctx['one'].title()", "ctx[2][1][0]", "ctx[1 + 1] [0]", "ctx['two']", "ctx['two'] or word", "word[0]", "word[9]", "'xyz'[1]", "[1, 2][1]", "ctx[\n2\n]", "no or fails.fails()", "word or fails.fails()", "(no or 1) + 2", "no or 1 + 2", "[no or 1, not no]", "android", "notable", "none[0]", "(no\nor word)", "word or", "word and and word", "or word", "word[", "word[]", "not"):
        try:
            out.append(eval(text, names))
        except NameError:
            out.append('NameError')
        except KeyError:
            out.append('KeyError')
        except IndexError:
            out.append('IndexError')
        except TypeError:
            out.append('TypeError')
        except ValueError:
            out.append('ValueError')
        except SyntaxError:
            out.append('SyntaxError')
    for text in ('1 or 2', 'not 1', '[1][0]', '(1 and 2)'):
        try:
            out.append(ast.literal_eval(text))
        except ValueError:
            out.append('ValueError')
    return out


def case_each_match_of_a_text():
    out = []
    pattern = re.compile(r'\{\{(.+?)(\|\|\|\s*(.*?))?\}\}')
    for text in ('{{ é }} and {{ b ||| c }}!', '{{}}', ''):
        out.append([(m.start(), m.end(), m.group(1), m.group(3)) for m in pattern.finditer(text)])
    found = re.finditer('x*', 'axb')
    out.append(next(found).group())
    out.append([m.start() for m in found])
    out.append(next(found, 'no more'))
    return out


def case_a_copy_has_the_same_in_it():
    inner = [1]
    given, pairs, fixed = {'a': inner}, [inner, 2], (inner,)
    one, two, three = copy.copy(given), copy.copy(pairs), copy.copy(fixed)
    one['b'] = 2
    two.append(3)
    inner.append(4)
    return [given, one, pairs, two, three, three is fixed, copy.copy('text'), copy.copy(None)]


def case_a_permission_that_is_missing():
    out = []
    try:
        raise PermissionError('no')
    except PermissionError as e:
        out.append(str(e))
    try:
        raise PermissionError('nor here')
    except OSError as e:
        out.append(str(e))
    try:
        raise OSError('a disk')
    except PermissionError:
        out.append('a permission')
    except Exception as e:
        out.append(str(e))
    return out


def case_pieces_of_markup():
    safe = Markup('<é>x</é>')
    return [safe[3:-4], safe[1], safe[-1], safe[::2], safe[5:2], safe[:3] + '<', type(safe[3:]) is Markup, type(safe).__name__, type(safe) is str]


class Tagged:
    def plain(self):
        return 1

    @classmethod
    def of_class(cls):
        return 2

    @staticmethod
    def alone():
        return 3


def case_a_bound_method_takes_no_attribute():
    out = []
    one = Tagged()
    for method in (one.plain, one.of_class, Tagged.of_class):
        try:
            method.tag = 1
            out.append(method.tag)
        except AttributeError:
            out.append('none')
    alone = Tagged.alone
    alone.tag = 4
    out.append(alone.tag)
    return out


def case_a_function_has_attributes():
    def counted(by=1):
        if not counted.calls:
            counted.began = by
        counted.calls += by
        return counted.calls

    counted.calls = 0
    same = counted
    out = [counted(), same(2), same.calls, counted.began, getattr(same, 'began'), hasattr(same, 'calls')]
    try:
        out.append(counted.missing)
    except AttributeError as e:
        out.append(str(e))
    return out


def case_parts_of_an_address():
    out = []
    for url in ('https://odoo.example:8069/a/b?c=d&e#f?g#h', '/web/image/1', '//host/x', 'HTTP:x', 'mailto:a@b', '1a:b', ':x', '?q', '#', '', '  /a\tb\n', 'http://h?x/y', 'a.b+c-d:/e', 'http:', 'x y:z', 'svn:p', 'foo:p', 'http:////x', 'é:x'):
        scheme, host, path, query, fragment = urllib.parse.urlsplit(url)
        parts = (scheme, host, path, query, fragment)
        out.append([list(parts), urllib.parse.urlunsplit(parts)])
    out.append(urllib.parse.urlunsplit(['http', 'h', 'p', '', 'f']))
    out.append(urllib.parse.urlunsplit(('', '', '//p', 'q', '')))
    out.append([urllib.parse.unquote(text) for text in ('a%20b+c', '%C3%A9é%', '%zz%4', '%ff')])
    out.append(urllib.parse.unquote('%2E%2e/x', errors='strict'))
    out.append(urllib.parse.urlencode({'id': '0208:0477472701', 'formats': None, 'a b&': 'é/~_.-+', 3: 1.5, b'\xff ': True}))
    out.append([urllib.parse.urlencode(given) for given in ([('a', 1), ['a', '€']], (), {}, {'a': ['x', 2], 'b': ''})])
    for wrong in (['ab'], [['a', 'b']], [1], [('a', 1, 2)], [('a', 1), ('b',)]):
        try:
            out.append(urllib.parse.urlencode(wrong))
        except TypeError as e:
            out.append(str(e))
        except ValueError:
            out.append('no pair')
    return out


def case_a_token_of_bytes():
    at = datetime(2026, 12, 29, 9, 30, 15, 250000)
    stamp = int(at.timestamp())
    said = json.dumps([5, [], None, 'signup é'])
    signed = hashlib.sha256(said.encode()).hexdigest()
    token = b"\x01" + stamp.to_bytes(8, 'little') + bytes.fromhex(signed) + said.encode()
    out = [at.timestamp(), datetime(1969, 12, 31).timestamp(), base64.urlsafe_b64encode(token).decode().rstrip('=')]
    out.append(max(map(datetime.timestamp, [at, datetime(1970, 1, 1)])))
    out.append([base64.urlsafe_b64encode(given) for given in (b'', b'a', b'ab', b'abc', b'\xff\xfe\xfd')])
    out.append([(258).to_bytes(2, 'big'), (0).to_bytes(0, 'big'), (255).to_bytes(), (2 ** 62).to_bytes(8, 'big'), bytes.fromhex('00fF')])
    out.append([(1).to_bytes(1, 'big', signed=False), bytes.fromhex(Markup('00ff')), datetime(1, 1, 2).timestamp()])
    for number, length, order in (
        (256, 1, 'big'), (1, 0, 'big'), (-1, 1, 'big'), (1, 1, 'middle'), (-1, 1, 'middle'),
        (256, 1, 'middle'), (1, -1, 'middle'), (-1, -1, 'big'),
    ):
        try:
            number.to_bytes(length, order)
        except (OverflowError, ValueError) as e:
            out.append(str(e))
    try:
        datetime(1, 1, 1, 23).timestamp()
    except ValueError as e:
        out.append(str(e))
    refused = 0
    try:
        (-1).to_bytes(1, 'big', False)
    except TypeError:
        refused += 1
    try:
        bytes.fromhex(string='00')
    except TypeError:
        refused += 1
    try:
        bytes.fromhex('00', '00')
    except TypeError:
        refused += 1
    out.append(refused)
    return out


def collected(item, into=[], *, by={}, plain={}):
    into.append(item)
    by[item] = len(into)
    return list(into), dict(by), plain


def case_a_default_that_calls_share():
    out = [collected('a'), collected('b'), collected('c', [1]), collected('d', by={})]
    return out + [collected('e')[2] is collected('f')[2]]


class Shown(float):
    def __new__(cls, value, digits=2):
        return super().__new__(cls, value)

    def __init__(self, value, digits=2):
        self.digits = digits

    def __str__(self):
        return '%.*f' % (self.digits, float(self))


class Bare(float):
    pass


def case_a_class_of_floats():
    a, b, nothing = Shown(1.255, digits=1), Shown(3), Shown(0)
    out = [str(a), str(b), f'{b}', '%s' % a, repr(a), a.digits, b.digits, float(a), int(b), round(a, 1), round(b)]
    out += [a + b, a * 2, 1 - a, -b, abs(Shown(-2.5)), sum([a, b, 1]), max(a, b) is b, a < b, b >= 3, b == 3, a == 1, a == Shown(1.255)]
    out += [bool(a), bool(nothing), isinstance(a, float), isinstance(a, Shown), isinstance(1.5, Shown), isinstance(a, int), '%.3f' % a, f'{a:.2f}']
    out += [json.dumps({'a': a}), type(a) is Shown, type(a + b) is float]
    bare = Bare('2.5')
    out += [str(bare), repr(bare), bare / 2, Bare() == 0, [bare], sorted([b, a, bare])[0] is a]
    try:
        Shown('x')
    except ValueError as e:
        out.append(str(e))
    return out


def case_divmod():
    out = [divmod(a, b) for a, b in [(17, 5), (-17, 5), (17, -5), (7.5, 2), (-7.5, 2), (True, 2)]]
    for a, b in [(1, 0), (1.0, 0)]:
        try:
            divmod(a, b)
        except ZeroDivisionError:
            out.append((a, b))
    return out


def case_range_with_a_step():
    out = [list(range(*of)) for of in [(0, 10, 3), (3, 9, 3), (3, 3, 2), (10, 0, -4), (-1, -9, -3), (0, 5, -1), (5, 0, 2), (2, 5, 1), (4,), (9223372036854775805, 9223372036854775807, 5)]]
    out.append([i for i in reversed(range(-1, -9, -3))])
    try:
        range(1, 2, 0)
    except ValueError as e:
        out.append(str(e))
    return out


def case_int_of_another_base():
    out = [int('Z', 36), int(' -ff ', 16), int('777', 8), int('101', base=2), int('12', 10), int('+b1', 36), int('١٢', 36)]
    for text, base in [('9', 8), ('', 36), ('-', 36), ('1 2', 36), ('1', 1), ('é', 36)]:
        try:
            int(text, base)
        except ValueError as e:
            out.append(str(e))
    try:
        int(12, 36)
    except TypeError as e:
        out.append(str(e))
    return out


def case_repr_of_what_is_not_printed():
    return ['a\xa0b', '\u202f', '\ufeff', 'a\u200d\u200c', '\u2028', '\u20dd', '\x7f\x00', '\xad', '\ue000', '\u0378', '\U000e0001', 'e\u0301', '\u0301', 'é €😀', {'\u3000': "it's\u200b"}]


def case_repr_of_the_views_of_a_dictionary():
    d = {'a': 1, 'b': [2]}
    return [repr(d.keys()), str(d.values()), f'{d.items()}', repr({}.keys())]


def case_repr_of_what_holds_itself():
    items, d = [1], {}
    items.append(items)
    items.append((items,))
    d['self'] = d
    d['items'] = [d]
    values = {}
    view = values.values()
    values['self'] = view
    twice = [items, items]
    pairs = {}
    seen = pairs.items()
    pairs['self'] = seen
    return [repr(items), repr(d), repr(view), repr(twice), repr(seen), repr([[], []])]


def case_repr_of_a_dictionary_that_changes_meanwhile():
    d = {'a': 1}
    d.update({'b': Meddling(d), 'c': 2})
    first = repr(d)
    return [first, d, repr({'x': Meddling([]), 'y': 0})]


def case_an_index_that_is_not_there():
    items, out = [1], []
    for ask in (lambda: items[1], lambda: (1, 2)[-3], lambda: 'ab'[2]):
        try:
            ask()
        except IndexError as e:
            out.append(str(e))
    try:
        items[3] = 1
    except IndexError as e:
        out.append(str(e))
    try:
        del items[1]
    except IndexError as e:
        out.append(str(e))
    return out


class Marked:
    def __init__(self, origin=None):
        self.origin = origin
        self.__hash = hash(origin or id(self))

    def __hash__(self):
        return self.__hash


class Loose:
    """ Its `__eq__` gives what decided it, which is not always a bool. """
    def __init__(self, origin=None, ref=None):
        self.origin, self.ref = origin, ref

    def __eq__(self, other):
        return isinstance(other, Loose) and (
            (self.origin and other.origin and self.origin == other.origin) or (self.ref and other.ref and self.ref == other.ref)
        )

    def __hash__(self):
        return hash(self.origin or self.ref or 0)


def case_an_equality_that_is_no_bool():
    a, b, c = Loose(1), Loose(1), Loose(None, 'x')
    return [a in [c, b], c in [a, b], len({a, b, c}), [a] == [b], [a] == [c], {a: 1} == {b: 1}, (c,) == (Loose(),), [b, c].index(c)]


def case_an_object_is_found_by_itself_first():
    x, y = Loose(), Loose()
    return [
        x in [x], x in [y], [x] == [x], [x] == [y], (y, x).index(x), {x: 1}[x], len({x, y, x}), {x: 1} == {x: 1}, {x: 1} == {y: 1},
        [y, x].count(x),
    ]


BINARY = memoryview


def case_a_type_that_no_value_has():
    return [isinstance(value, BINARY) for value in (b'x', 'x', 1, None)] + [isinstance(b'x', (BINARY, bytes))]


def case_the_numbers_in_a_bytearray():
    safe = frozenset(bytearray(b'/: ')) | frozenset(b'ab') - set(bytearray(b'b'))
    signed = f'{-171:06X} {-171:x} {10:X}'
    table = [chr(c) if c in safe else f'%{c:02X}' for c in range(256)]
    return [
        signed, sorted(safe), ''.join([table[c] for c in 'a/ü b'.encode()]), list(bytearray(b'xy')), isinstance(b'x', bytearray),
        isinstance('x', (bytearray, str)), sum(bytearray(3)), tuple(bytearray([1, 2])),
        [n for n in b'\x00z'], isinstance(b'', Iterable),
    ]


def case_repeated_without_end():
    out = []
    for much in (b'abc', 'abc', 'é', 'éé', '', [None], (None, 1), b'', []):
        try:
            out.append(much * 9223372036854775807)
        except OverflowError as e:
            out.append(('overflow', str(e)))
        except Exception as e:
            out.append(('other', str(e)))
    return out


def case_bytes_of_numbers():
    out = [bytes('é', encoding='utf-8'), bytes('é', 'utf-8'), bytes([False, True]), list(bytearray('é', 'utf-8')), bytes(), bytes(2), bytes([1, 255]), bytes(b'ab'), bytes((104, 105)).decode(), sys.getdefaultencoding()]
    out += [bytes(True), bytes(False)]
    try:
        bytes(9223372036854775807)
    except OverflowError as e:
        out.append(str(e))
    for call in (lambda: bytes(-1, 'utf-8', 'strict', 1), lambda: chr(-1, 0)):
        try:
            call()
        except TypeError:
            out.append('no such argument')
    for wrong in ([256], 'text', [None], -1):
        try:
            bytes(wrong)
        except (TypeError, ValueError) as e:
            out.append(str(e))
    return out


def case_bytes_of_other_kinds_of_text_and_number():
    out = [
        bytes(Markup('é'), 'utf-8'), bytes('é', Markup('utf-8'), Markup('strict')), 'é'.encode(Markup('utf-8')),
        bytes([Level.MIDDLE, 2]), bytes((Level.LOW,)), bytes(Level.HIGH),
    ]
    for call in (
        lambda: bytes(encoding='\0'), lambda: bytes(errors='\0'), lambda: bytes('x', errors='\0'), lambda: bytes(3, encoding=5),
        lambda: bytes(encoding='\0', errors=5), lambda: bytes(encoding='utf-8'), lambda: bytes(errors='x'),
        lambda: bytes(Markup('x')), lambda: bytes(encoding=None), lambda: bytes('x', 'utf-8', None),
    ):
        try:
            call()
        except (TypeError, ValueError) as e:
            out.append(str(e))
    return out


def case_the_character_of_a_number():
    out = [chr(97), chr(0x20AC), chr(0x10FFFF) == '\U0010ffff', chr(0)]
    for wrong in (-1, 0x110000):
        try:
            chr(wrong)
        except ValueError as e:
            out.append(str(e))
    for wrong in (2147483648, -2147483649):
        try:
            chr(wrong)
        except OverflowError as e:
            out.append(str(e))
    return out + [chr(True)]


def counted(upto, log):
    """ Says what it does and when. """
    log.append('begins')
    for n in range(upto):
        log.append(f'gives {n}')
        try:
            yield n
        except ValueError:
            log.append('not here')
    log.append('ends')


def chained(log, stop=None):
    yield 'a'
    yield from counted(2, log)
    if stop:
        return
    log.append('after')
    yield 'b'


def case_a_generator_runs_as_far_as_it_is_asked():
    log = []
    first = counted(3, log)
    log.append('made')
    out = [next(first)]
    log.append('one')
    out += [n * 10 for n in first]
    out.append(next(first, 'none'))
    for item in chained(log):
        log.append(item)
    out.append(list(chained(log, stop=True)))
    # One that nobody finishes.
    left = counted(5, log)
    next(left)
    return [out, log, [a for a, b in zip(counted(3, []), counted(1, []))]]


def shared(values):
    """ Reads what its caller changes between two items. """
    while values:
        values['seen'] = values.get('seen', 0) + 1
        yield values.pop('next', None)


def case_a_generator_sees_what_changes_meanwhile():
    values, out = {'next': 1}, []
    for item in shared(values):
        out.append((item, dict(values)))
        if item == 3:
            values.clear()
        elif item:
            values['next'] = item + 1
    return out


def failing():
    yield 1
    raise ValueError('no')


def stopping():
    yield 1
    next(iter(()))


def case_an_error_in_a_generator():
    out = []
    for make in (failing, stopping):
        items = make()
        try:
            for item in items:
                out.append(item)
        except (ValueError, RuntimeError) as e:
            out.append(str(e))
        out.append(next(items, 'ended'))
    return out


def nested(tree):
    yield tree[0]
    for branch in tree[1:]:
        yield from nested(branch)


def case_a_generator_function_within_a_function():
    base, seen = 10, []
    def above(n):
        for i in range(n):
            seen.append(i)
            yield base + i
    first, second = above(2), above(3)
    out = [next(first), next(second), next(second), list(first)]
    base = 100
    return [out, list(second), list(above(1)), seen]


def case_generators_within_generators():
    deep = [0]
    for n in range(1, 30):
        deep = [n, deep, [n * 100]]
    return [list(nested([1, [2, [3]], [4]])), sum(nested(deep)), len(list(nested(deep)))]


def case_id_of_an_object():
    a, b, items, other = Marked(), Marked(), [1], [1]
    same = a
    return [
        id(a) == id(same), id(a) == id(b), id(items) == id(other), id(items) == id(items), id({}) > 0, id(object()) > 0,
        hash(Marked(5)) == hash(Marked(5)), hash(a) == hash(b), len({a, same, b}),
    ]


class Step(NamedTuple):
    """What a template goes on with, as Odoo's renderer has it."""
    name: str
    values: dict | None
    scope: bool = False

    def __bool__(self):
        return bool(self.name)

    @property
    def shown(self):
        return f'<{self.name}>'


class Pair(NamedTuple):
    a: int
    b: int


class Heir(Pair):
    def total(self):
        return self.a + self.b


def case_a_tuple_has_names():
    step = Step('a', values={'x': 1})
    name, values, scope = step
    return [
        step.name, step.values, step.scope, name, values, scope, step.shown, bool(Step('', None)), len(step), step[0], step[-1],
        step[0:-1], step[1:], list(step), tuple(step), repr(step), str(Pair(1, 2)), f'{Pair(1, b=2)}', Step(*step).scope,
        Step(*(step[0:-1] + ((1, 2),))).scope, isinstance(step, tuple), isinstance(step, Step), isinstance(step, (str, list)),
        isinstance(step, Pair), Pair(1, 2) == (1, 2), (1, 2) == Pair(1, 2), Pair(1, 2) == Pair(1, 3), Pair(1, 2) != [1, 2],
        Pair(1, 2) + (3,), (0,) + Pair(1, 2), Pair(1, 2) * 2, Pair(1, 2) < Pair(1, 3), (2, 0) > Pair(1, 9), max(Pair(1, 2), Pair(3, 0)).a,
        '%s-%s' % Pair(1, 2), 2 in Pair(1, 2), 3 in Pair(1, 2), Heir(3, 4).total(), Heir(3, 4) == Pair(3, 4), Heir(3, 4),
        [Pair(1, 2)].index((1, 2)), step.values is values,
    ]


def case_a_text_is_counted_in_another():
    return ['a\nb\n'.count('\n'), 'aaaa'.count('aa'), 'äö'.count(''), ''.count(''), 'a'.count('b'), [1, 1].count(1)]


def case_a_part_of_bytes():
    return [b'iVBOR'[:1], Markup('<é>').encode(), b'abc'[1:], b'abc'[-2:-1], b'abc'[5:], {b'i': 'png'}.get(b'iVBOR'[:1], 'jpg')]


def case_what_has_a_length():
    given = [
        [], (), {}, set(), frozenset(), '', b'', Markup('a'), {}.items(), Pair(1, 2), Tree(), None, 1, True, 1.5, len,
        iter([]), Countdown(1), date(2024, 1, 1),
    ]
    return [isinstance(one, Sized) for one in given]


def case_a_tuple_with_names_lacks_two():
    return Step()


def case_a_tuple_with_names_lacks_one():
    return Step('a', scope=True)


def case_not_lowered_is_a_tuple_with_names_as_a_key():
    return {Pair(1, 2): 1}


def case_not_lowered_is_a_tuple_with_names_that_is_replaced():
    return Pair(1, 2)._replace(a=3)


class Counted(NamedTuple):
    count: int
    index: int = 2


class Hiding(Pair):
    a = 9


class Checked(Pair):
    def __init__(self, a, b):
        if a < 0:
            raise ValueError('negative')


class Upside(NamedTuple):
    a: int

    def __lt__(self, other):
        return self.a > other.a


class Always(NamedTuple):
    a: int

    def __getitem__(self, key):
        return 99


def case_a_tuple_with_names_is_a_class_like_others():
    pair, out = Pair(1, 2), []
    for call in (lambda: Hiding(b=2), lambda: Checked(-1, 2)):
        try:
            call()
        except TypeError:
            out.append('lacks one')
        except ValueError as e:
            out.append(str(e))
    return out + [
        pair[::1], pair[::-1], pair[::2], b'abcd'[::2], b'abcd'[::-1], Counted(3).count, Counted(3).index, Checked(1, 2),
        Hiding(1, 2).b, Upside(1) < Upside(2), sorted([Upside(1), Upside(2)]), Always(1)[0],
    ]


def case_not_lowered_is_a_comparison_of_its_own_within_a_sequence():
    return (Upside(1),) < (Upside(2),)


def case_not_lowered_is_a_slice_for_a_getitem_of_its_own():
    return Always(1)[:]


class Unequal:
    def __eq__(self, other):
        raise ValueError('not comparable')


def _what_raises_before_an_item():
    yield Unequal() in [1]
    yield 'not reached'


def case_an_error_before_an_item_ends_the_generator():
    items, out = _what_raises_before_an_item(), []
    for _ in range(2):
        try:
            out.append(next(items, 'at its end'))
        except ValueError as e:
            out.append(str(e))
    return out


PENDING = _what_raises_before_an_item()


def case_not_lowered_is_a_generator_of_a_module():
    return next(PENDING, None) is None


class Holder:
    def __init__(self, items):
        self.items = [items]
        self.itself = self


HOLDER = Holder(_what_raises_before_an_item())


def case_not_lowered_is_an_object_of_a_module_with_a_generator():
    return HOLDER.itself is HOLDER
