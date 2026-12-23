"""Programs whose results the lowered Rust must share with CPython.

Every function named case_* takes nothing. `record.py` runs them on CPython and
writes what they return, or the exception they raise.
"""
import math
from collections import defaultdict

LIMITS = {'low': 0.1, 'high': 9.5}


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
    return [x := 3]
