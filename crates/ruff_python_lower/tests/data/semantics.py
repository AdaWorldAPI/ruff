"""Programs whose results the lowered Rust must share with CPython.

Every function named case_* takes nothing. `record.py` runs them on CPython and
writes what they return, or the exception they raise.
"""
import calendar
import math
from collections import Counter, defaultdict
from datetime import date, datetime, timedelta

from dateutil.relativedelta import relativedelta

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
