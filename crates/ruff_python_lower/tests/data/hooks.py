"""Says something to another module when it is imported."""
import re

from registry import add

add('hooked')
# Nobody calls it, so nobody misses the name.
(lambda: add(nobody))


def touch():
    return 'touched'

PAIR = re.compile(r'(\w)=(\d)')
