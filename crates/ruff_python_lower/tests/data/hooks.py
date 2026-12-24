"""Says something to another module when it is imported."""
from registry import add

add('hooked')
# Nobody calls it, so nobody misses the name.
(lambda: add(nobody))


def touch():
    return 'touched'
