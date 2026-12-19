"""Lets pyarrow's threads finish with Python objects before Python shuts down.

pyarrow reads from its own threads. Such a thread hands over the last result
and only then drops what it held of the filesystem, the file and the bytes
read, for which it needs the interpreter. When the main program ends in that
moment, the interpreter is already shutting down: Python suspends the thread
for good, and pyarrow, which joins its threads when the process exits, waits
forever (seen with s3fs too). Exit handlers run before that point of no
return, with the interpreter still working, so waiting here until those
threads are quiet closes the gap.

There is nothing to count: most of these objects are pyarrow's. What can be
seen is whether other threads of the process use the CPU.
"""

from __future__ import annotations

import sys
import time

#: Quiet means: the other threads used next to no CPU for this long. A thread
#: needs far less for dropping its references once it runs.
QUIET = 0.010
#: A program may have busy threads of its own: exit anyway after this.
LIMIT = 0.200
_STEP = 0.002
_IDLE_SHARE = 0.1


def _others() -> float:
    """CPU seconds used by all threads but this one."""
    return time.process_time() - time.thread_time()


def wait_for_arrow() -> None:
    """The exit handler. Costs about ``QUIET``, and nothing without pyarrow."""
    if "pyarrow" not in sys.modules:
        return
    now = time.monotonic()
    end, quiet_since, used = now + LIMIT, now, _others()
    while now < end and now - quiet_since < QUIET:
        # Releases the interpreter, which is what those threads wait for.
        time.sleep(_STEP)
        before, now = now, time.monotonic()
        was, used = used, _others()
        if used - was > _IDLE_SHARE * (now - before):
            quiet_since = now
