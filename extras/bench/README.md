# Process wall time for the pre-tool gate

Run the standard-library script from a checkout with Python 3.10+ and Git on PATH. Supply absolute paths to two locally built binaries.

    python extras/bench/gate_latency.py --baseline /path/to/old/plug --candidate /path/to/new/plug --rounds 25 --workers 1

Use three workers for contention. Each arm uses a disposable copy of the fictional English policy. One warm-up pass precedes a fixed sequence of four cases per round. Only hook JSON is passed to the binaries. None of the commands inside that JSON are executed. The report includes launch and journal time, percentiles and decision errors by class. It does not measure an interactive client or claim these four cases represent your workload. Nonzero exit means the candidate made an incorrect decision or a run was incomplete.
