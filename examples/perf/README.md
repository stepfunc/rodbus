# Performance Test

Loopback performance test that spins up an in-process TCP server and client, then measures
request throughput over a configurable duration.

## Usage

```bash
cargo build --release -p example-perf
./target/release/example-perf [OPTIONS]
```

### Options

| Flag | Description | Default |
|------|-------------|---------|
| `-s` | Number of parallel sessions, each a connection | 1 |
| `-t` | Number of tasks making requests on each connection, each waiting for its response before the next | 1 |
| `-r` | Number of registers each request reads, up to 125 | 125 |
| `-n` | Number of runs. The last line gives their median | 1 |
| `-c` | Duration of each run in seconds | 5 |
| `-l` | Enable tracing/logging | false |
| `-p` | TCP port | 40000 |

## Comparing two versions

Throughput over loopback is mostly the operating system's work, and varies by several percent from run to run. So
start each version several times, in turns (`-n 3 -c 2`), compare their medians, and count instructions, as below, to see a change in the
library itself.

## Profiling with Valgrind

Valgrind provides deterministic, reproducible measurements that are independent of system load.

### Instruction counts (callgrind)

Measures total CPU instructions executed. Useful for detecting changes in serialization,
parsing, and other CPU-bound code paths.

```bash
valgrind --tool=callgrind ./target/release/example-perf -s 1 -c 1
```

Divide the instructions collected by the number of requests that the run prints, since a run lasts a fixed time and not a fixed
number of requests. The result includes the runtime's work and starting up, so give both versions runs of the same length, long enough for
tens of thousands of requests. Produces a `callgrind.out.<pid>` file. Use `callgrind_annotate` to inspect:

```bash
callgrind_annotate callgrind.out.<pid>
```

### Allocation profiling (dhat)

Counts heap allocations, bytes allocated, and allocation lifetimes per call site.
Useful for verifying that allocation-reduction optimizations have the expected effect.

```bash
valgrind --tool=dhat --dhat-out-file=/tmp/dhat.out ./target/release/example-perf -s 1 -c 1
```

To view results, open `/usr/libexec/valgrind/dh_view.html` in a browser and load the output file.
