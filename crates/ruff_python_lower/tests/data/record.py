# /// script
# requires-python = "==3.12.*"
# dependencies = ["python-dateutil", "markupsafe"]
# ///
"""Run every case of semantics.py on CPython.

`PYTHONHASHSEED=0 python3.12 record.py > semantics.expected.tsv`: without the seed a
set of texts has another order on every run. The time is that of UTC wherever this
runs, as in the polyfill.
"""
import os
import time

os.environ["TZ"] = "UTC"
time.tzset()

import semantics  # noqa: E402

for name in sorted(n for n in dir(semantics) if n.startswith("case_")):
    try:
        print(name, repr(getattr(semantics, name)()), sep="\t")
    except Exception as e:
        kind = "KeyError" if type(e) is KeyError else type(e).__name__
        print(name, f"!{kind}", sep="\t")
