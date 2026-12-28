<p align="center">
  <img src="https://github.com/frond-lang/assets/blob/main/logo.png?raw=true" alt="Frond" width="200">
</p>

# Frond

Frond is a statically typed programming language. The self-hosted [native compiler](frondc/README.md) emits an object file and an executable from a `.frond` entry point. Native functional, backend, memory/LXR, negative, fixed-point and package checks run against `fronc`. Rust unit tests and differential-oracle checks run in a scheduled/manual maintenance workflow. Current-format `.fndo` checks and Linux musl tests have separate manual maintenance workflows.

The cross-release `.fndo` compatibility window ended when `v0.3.0-beta` was published on 2026-12-25. `.fndo` remains a Rust-host maintenance artifact and is not a native release format. During the current runtime ABI migration, CI uses a temporary Rust-host-built `.fndo` only to create the first native compiler for each target. All subsequent fixed-point and release checks use native `fronc`.

The source repository is licensed under [MIT](LICENSE). See the [changelog](CHANGELOG.md) and [supported platform requirements](SUPPORTED_PLATFORMS.md).

## Native compiler

With a bootstrapped compiler and a configured LLVM toolchain, run these commands from this directory.

```bash
fronc check --std std path/to/Main.frond
fronc native --std std path/to/Main.frond
```

The [standard library](frondc/STDLIB_ARCHITECTURE_PLAN.md) supplies storage, atomics and platform primitives. The compiler selects [LXR or regions](frondc/MEMORY_ARCHITECTURE.md) and emits the selected code into the same LLVM module as the program. Each entry produces one object file.

## Standalone native compiler releases

Release archives named `fronc-<target>` contain `bin/fronc`, `std/` and the
matching LLVM/lld assets under `assets/toolchain/`. `MANIFEST.sha256` records
hashes for all other packaged files. The packaged compiler is the self-hosted
native compiler and does not need Rust at runtime. Add `bin` to `PATH` and
invoke it from any directory.

Linux needs glibc 2.28 or newer, `libgcc_s.so.1`, and a system C++ runtime
providing `GLIBCXX_3.4.22` and `CXXABI_1.3.11`. macOS archives include a
checksummed `libSystem` link interface for lld and use the system runtime.
Windows archives include the native link-view files used by lld.

```bash
fronc native path/to/Main.frond
```

The compiler finds the bundled standard library and link view beside its own
executable. `--std`, `FRONDC_STD_ROOT` and `FRONDC_TOOLCHAIN` remain available
for development and cross-target builds. The Rust `frond` binary remains available for current-format `.fndo` maintenance and interpreter-compatible development. After the ABI transition release, subsequent native releases will bootstrap from the preceding compatible native release.

## Branch policy

`dev` is the development branch. New work and pull requests target `dev`, and
its pushes run the full CI matrix. `main` is the default and release branch.
Changes reach `main` through a reviewed merge from `dev`.

## Build the Rust host

```bash
cargo build --release --manifest-path core/Cargo.toml
# Binary: core/target/release/frond
```

The Rust host remains available for interpreter-compatible development and
current-format `.fndo` maintenance. Cross-release `.fndo` compatibility is not
guaranteed. Rebuild artifacts from source when a format or runtime ABI change
requires it. Thread support increased the compute function table from 352 to
357 entries.

## Quick Start

```bash
# Create a new project
frond init myapp
cd myapp

# Compile and run
frond run

# Or compile only
frond build
# Execute the artifact
frond run out/myapp.fndo
```

Generated project layout:

```
myapp/
├── Root.toml        # Project manifest
└── src/Main.frond   # Entry point
```

Default entry:

```frond
import std.io.Console.{println}

fun main(): void {
    println("Hello, Frond!")
}
```

The default-visible standard modules are `std.core.error.Err`, `std.core.error.Error` and
`std.core.iter.Iterator`. Import console I/O, sorting and domain-specific errors where you use
them. The compiler provides reflection methods such as `.repr()` and `.type_name()` directly.

## Language Tour

See the [Frond language reference](LANGUAGE.md) for the complete syntax and current support boundaries.

```frond
import std.io.Console.{println}

// Variables
val x: i32 = 42
var counter: i32 = 0

// Functions and generics
fun add(a: i32, b: i32): i32 { a + b }
fun identity<T>(x: T): T { x }

// ADTs and pattern matching
type Shape = | Circle(f64) | Rect(f64, f64)

fun area(s: Shape): f64 {
    match s {
        Circle(r) => 3.14159 * r * r
        Rect(w, h) => w * h
    }
}

// Records
type Point = Point(x: i32, y: i32)
val p = Point(3, 4)

// Error handling
fun safeDiv(a: i32, b: i32): Throw<i32, Error> {
    if b == 0 { throw Error("div by zero") }
    Ok(a / b)
}

// Async and channels
import std.time

async fun fetch(): Async<i32> {
    Timer(1).await()
    42
}

val ch = channel<i32>(2)
ch.send(10)
ch.recv()  // 10

// String interpolation
println("sum = {1 + 2}, point = {p}")
```

## Processes

Import `std.os.Proc` for child processes and information about the current program. Both the Rust host and LLVM executables support `Proc.args()`, `Proc.getpid()`, `Proc.run()`, `Proc.capture()`, and `Proc.spawn()`. Supply the program and arguments separately. For a shell command use `Proc.system()`.

A spawned child exposes `pid()`, `wait()`, `wait_timeout(ms)`, and `kill()`. A timeout returns `Ok(null)` and leaves the handle usable. Call `wait()` after `kill()` to collect the exit status. `Proc.exit(code)` terminates immediately and skips deferred cleanup.

## Coroutines

Calling an `async fun` evaluates its arguments and returns a cold `Async<T>` handle. The body starts on its first await. A nested async call also stays cold until explicitly awaited, and returning its handle requires a nested result such as `Async<Async<T>>`. Each thread runs its own scheduler, and tasks stay on that thread for their entire lifetime. This example awaits two tasks in sequence and prints `answer = 42`.

Modules may pair a synchronous function with an `async fun` of the same name when their parameter and generic signatures match. Their return types may differ. A bare `f()` selects the synchronous version, and `f().await()` selects the asynchronous version and starts its task.

```frond
import std.io.Console.{println}
import std.time

async fun delayed(n: i32): Async<i32> {
    Timer(1000000).await()
    n
}

fun main(): void {
    val first = delayed(40)
    val second = delayed(2)
    val a = first.await()
    val b = second.await()
    println("answer = {a + b}")
}
```

- The first `task.await() -> T` starts the task and suspends only the caller until it finishes. The task runs once. Multiple callers and repeated awaits receive the same result. Awaiting a cancelled task propagates cancellation to the caller. Dropping a cold handle discards its body without running it.
- `task.cancel() -> void` requests cooperative cancellation. Repeating it is safe. A task cancelled before its first turn skips its body. Registered `defer` blocks run in reverse order and may themselves await other tasks. Cancelling a waiter leaves the task it was waiting for running.
- When the thread entry returns, the scheduler cancels unfinished tasks and waits for their cleanup. If cancellation reaches the main entry, execution ends after cleanup. If it reaches a worker entry, `join()` returns a `ThreadError`.

`Async<T>` stays local, including inside captures, messages and atomic values. Use a regular function as the entry to `Thread.spawn`, create and await tasks inside it, and return the resulting value. A blocking call such as `join()` pauses every coroutine on the calling thread.

## OS threads

Import `std.os.Thread` to run a zero-argument function on a new OS thread. The same API works in `frond run`, host-built `.fndo` programs and LLVM executables built with `fronc native`.

```frond
import std.io.Console.{println}
import std.os.Thread

fun answer(): Throw<i32, ThreadError> {
    val base = 40
    val handle = Thread.spawn(fun(): i32 {
        Thread.yield_now()
        base + 2
    })?
    handle.join().await()
}

fun main(): void {
    val id = Thread.current_id()
    match answer() {
        Ok(n) => println("thread {id} received {n}"),
        Err(e) => println(e.message),
    }
}
```

- `Thread.spawn(task)` returns `Throw<JoinHandle<T>, ThreadError>`. Each worker has its own heap and event loop. The runtime snapshots the task's captures and all initialized globals at spawn. Changes to ordinary data stay local to the worker.
- `handle.join()` blocks the current OS thread and consumes the shared join right. `handle.join().await()` selects the async overload and suspends the current coroutine while waiting for the worker. `handle.is_finished()` checks completion without using the join right. Copies of a handle share one join, including copies transferred to another thread. A second join, cancellation reaching the worker entry, or an untransferable result returns an error. The Rust host also reports worker panics. A fatal native trap terminates the process. Cancelling `join().await()` releases that waiter's handle copy. Dropping the last handle detaches the worker, which continues until it exits. Join before program exit if the work must finish.
- `Thread.current_id()` returns a stable, process-local `u64`. `Thread.yield_now()` gives the OS scheduler a chance to run another thread and returns `void`.

Scalars, strings, arrays, records and closures with transferable captures are copied. Aliases and cycles within a snapshot stay intact in the copy. Ordinary object graphs and nested snapshots reached through shared channels and atomics have no fixed depth limit. `JoinHandle` values can cross thread boundaries and share one join right. Async tasks and native resources remain local to their creating thread. These transfer failures return `ThreadError`. Read `e.message` for the reason. Use `std.os.Proc` for child processes.

### Shared channels and atomics

`Channel<T>`, `Sender<T>`, `Receiver<T>` and `Atomic<T>` keep their shared state across captures, globals, messages and thread results. This example prints `answer = 42`.

```frond
import std.io.Console.{println}
import std.os.Thread

fun exchange(): Throw<Throw<i32, Error>, ThreadError> {
    val replies = channel<i32>(1)
    val total = atomic(0i32)
    val worker = Thread.spawn(fun(): Throw<void, Error> {
        total.store(40)?
        replies.send(2)?
        Ok(void)
    })?
    val worker_result = worker.join().await()?
    match worker_result {
        Ok(_) => {
            val n = replies.recv()
            Ok(Ok(total.load() + n))
        },
        Err(e) => Ok(Err(e)),
    }
}

fun main(): void {
    match exchange() {
        Ok(Ok(n)) => println("answer = {n}"),
        Ok(Err(e)) => println(e.message),
        Err(e) => println(e.message),
    }
}
```

- `send` returns `Throw<void, Error>`. Capacity `0` means unbounded. Sending to a full or closed channel returns an error without changing the queue. Use `?` in a `Throw`-returning function or match `Ok` and `Error`. Each message goes to one receiver. `recv()` and `select` wake on a send or `close()`, including from another thread. After close, receivers drain queued messages before receiving `null`. Use a nullable element type if you need to match that end condition.
- `load` returns the current value. `store`, `swap` and `compare_exchange` return `Throw<_, Error>` because publishing a value can fail when it cannot cross a thread boundary. `swap` returns the previous value. `compare_exchange(expected, next)` updates the value only on a match and returns whether it succeeded. Use it in a retry loop for concurrent increments.
- Shared channels and atomics copy ordinary mutable payloads on publication. Mutating an array after `send` or `store` leaves the published copy unchanged. Each `load()` returns a private copy of such data. Nested channels and atomics continue to share state. A write that would link shared channels or atomics into a cycle is rejected and leaves the destination unchanged.

## CLI Commands

| Command | Description |
|---------|-------------|
| `frond init [name]` | Scaffold a new project |
| `frond build [-O N]` | Compile to `.fndo` (`-O 0..3`, default 2) |
| `frond run [-O N]` | Compile and run |
| `frond run <file.fndo>` | Execute a compiled artifact |
| `frond debug --stage S` | Diagnostics (`tokens`/`ast`/`check`/`sema`/`load`/`ty-ops`/`emit-c`/`full`) |
| `frond inspect <file.fndo>` | Inspect `.fndo` metadata |
| `frond fmt` | Format source code |
| `frond lint` | Lint source code |
| `frond lsp` | Start the language server |
