# frondc — Frond 自托管编译器

[标准库与编译器分工](STDLIB_ARCHITECTURE_PLAN.md) 说明通用能力、目标策略与后端绑定的归属。[原生内存架构](MEMORY_ARCHITECTURE.md) 说明自举任务区域、普通程序的 LXR、共享资源管理和实测结果。

`fronc native --std <std 目录> <入口.frond>` 将用户代码和所需的目标模块编译到同一个目标文件。一次命令可以编译多个入口。同名产物按出现顺序加 `_2`、`_3` 等后缀。Windows 上，多入口命令若包含非 ASCII 基名，本次命令统一使用 `frondc_entry_N` 形式的 ASCII 基名，避免 Unicode 大小写折叠造成重名。普通程序使用 LXR，自举编译器使用 Region。

## 原生目标和链接

`--target <目标三元组>` 选择生成代码的平台。交叉链接时用 `--linkview <目录>` 指定目标启动文件和运行库。只需要目标文件时用 `--emit-obj`。`--run` 仅支持当前宿主目标。

| 目标 | 链接所需文件 |
|---|---|
| Linux GNU | `Scrt1.o`、`crti.o`、`crtn.o`、`libc.so.6`、`libc_nonshared.a`、`libgcc.a` 和 `libdl.so.2` |
| Windows x86_64 GNU | MinGW 的 MSVCRT 启动文件、导入库和 `libgcc.a` |
| Windows ARM64 GNU | LLVM-MinGW 的 UCRT 启动文件、导入库、以 `libgcc.a` 命名的 compiler-rt 和提供 `f128` 运算的 `libcompiler_builtins.a` |
| Windows x86_64 MSVC | `libcmt.lib`、`libvcruntime.lib`、`libucrt.lib` 和 `kernel32.lib` |
| macOS | `libSystem.tbd` 或由 `SDKROOT` 指定的 macOS SDK。使用 `f128` 运行时运算的程序还需要对应架构的 `libcompiler_builtins.a` |

Windows 上的 Rust 宿主使用 MSVC。原生后端默认选择 `x86_64-w64-windows-gnu` 或 `aarch64-w64-windows-gnu`，两个架构的网络程序都需要 `libws2_32.a`。从 [LLVM 21.1.8 发行版](https://github.com/frond-lang/llvm/releases/tag/llvm-static-21.1.8) 获取工具链时，x86_64 使用 `llvm-static-x86_64-pc-windows-msvc.tar.gz`，ARM64 使用 `llvm-static-aarch64-w64-windows-gnu.tar.gz`。将 `FRONDC_TOOLCHAIN` 指向解包后包含 `bin`、`lib` 和 `linkview` 的目录。

macOS 链接时，编译器会检查链接目录中的 `libcompiler_builtins.a`。原生发行包包含该静态库和许可证。ABI 过渡期间，CI 从目标架构的 Rust 工具链补齐旧版 LLVM 资产中缺失的静态库，并从 `rust-src` 复制许可证。配置兼容的原生 seed 后，CI 使用已校验的随包工具链。使用旧版 LLVM 工具链开发时，可用以下命令补齐静态库。交叉编译时请将 `target` 改为已安装的目标三元组，并将 `view` 指向该目标的链接目录。

```bash
target="$(rustc -vV | sed -n 's/^host: //p')"
view="$FRONDC_TOOLCHAIN/linkview"
libdir="$(rustc --print target-libdir --target "$target")"
cp "$libdir"/libcompiler_builtins-*.rlib "$view/libcompiler_builtins.a"
```

受支持的六个平台、系统下限和链接要求见 [`SUPPORTED_PLATFORMS.md`](../SUPPORTED_PLATFORMS.md)。Windows ARM64 的 CI 会逐代检查 PE 与 COFF 架构，Linux ARM64 另有 QEMU Alpine 下的 O0/O2 复验记录。此前 CI 记录只适用于对应的旧提交，不能替代当前源树的六平台 CI、发行包解包和 link-view 复验。当前 ABI 迁移的准入状态见 [Stage 4c 退役评估](STAGE4C_RETIREMENT_ASSESSMENT.md)，历史运行记录见[自举计划](BOOTSTRAP_PLAN.md)。

Rust 宿主仍用于差分对照和 `.fndo` 当前格式维护。跨版本 `.fndo` 兼容窗口在
`v0.3.0-beta` 发布时结束。ABI 迁移期间，每个平台先由 Rust 宿主生成临时
`.fndo`，再交给 native `fronc` 完成三代固定点和其余原生门禁。该临时文件不会
打入发行包。首个兼容迁移版发布后，常规发行工作流恢复用上一版兼容的原生
`fronc` 自举。已发布的原生发行包不需要 Rust 运行。计算函数表已增至 357 项，
solidify schema 为 8，旧 `.fndo` 需从源码重新构建。Frond 编写的编译器从 AST
直接生成 LLVM IR。

## 进程、线程和协程

用 `fronc native --std std Main.frond` 编译[并发示例](../README.md#os-threads)。生成的程序直接调用目标系统，调度器和跨线程数据传递代码随程序一起链接。

- `std.os.Proc` 支持启动子进程、捕获输出、读取 PID、等待、超时和终止。Windows 使用宽字符命令行，POSIX 使用 `posix_spawnp`。
- `std.os.Thread` 提供 `spawn`、`current_id`、`yield_now`、`JoinHandle<T>.join()` 和 `is_finished()`。裸写 `join()` 会阻塞当前 OS 线程，`join().await()` 会挂起当前协程等待线程完成，同线程的其他协程仍可运行。每个线程拥有独立的堆、全局变量快照和协程调度器。普通对象按图复制并保留别名与循环引用，深度由显式工作栈处理。Channel、Sender、Receiver 和 Atomic 共享状态，嵌套共享状态也用工作队列遍历，没有固定层数上限。`JoinHandle` 可跨线程传递，所有副本共享一次 join。取消 `join().await()` 会释放等待者持有的句柄副本；丢弃最后一个句柄会让 worker 脱离管理并继续运行。Async 任务句柄及具有线程亲和性或原生所有权的资源句柄不能跨线程传递。AcceptResult 携带刚接受的套接字句柄，也不能跨线程传递。Rust 宿主会把 worker panic 转成 `ThreadError`，原生 fatal trap 会终止整个进程。
- 调用 `async fun` 会立即求值参数并返回冷 `Async<T>` 任务。任务体在首次 `.await()` 时启动，后续等待共享同一结果。异步函数体内的另一个异步调用也保持冷态，必须显式 `.await()` 才会启动；要返回任务句柄，结果类型需写成 `Async<Async<T>>`。async 函数必须把返回类型写成 `Async<T>`，普通 `fun` 不能返回 `Async<T>`。`task.cancel()` 请求协作取消。挂起、循环检查点和函数返回路径会处理取消，已登记的 `defer` 逆序运行并可继续等待异步清理。显式使用阻塞 join 和进程等待会暂停当前线程上的调度。

整数溢出按操作数位宽环绕，包括最小有符号整数除以 `-1`。Rust 宿主和原生后端对整数除零、取模零及越界移位采用相同规则。非入口函数返回 `Throw<T, E>` 且 `E` 能接收 `ArithmeticError` 时，运算错误会运行已登记的 `defer`，再作为 `Throw` 返回。其他情况会触发进程 trap。`ArithmeticError` 作为普通错误值显式返回时，仍按普通控制流处理。

固定数组注解 `T[N]` 要求值的长度已知且等于 `N`。静态长度不符会在类型检查时报错，动态数组不能传入固定长度参数或注解。固定数组可以传给动态数组参数或注解。

原生调度器在 Windows 上使用 Fiber，在 Linux 和 macOS 上使用 `ucontext`。编译器自身的 Region 自举路径保留同步调用约定。实现细节见[原生内存架构](MEMORY_ARCHITECTURE.md#并发程序的所有权与调度)。

## 错误传播和清理

对 `Throw<T, E>` 使用 `?` 时，成功路径取出 `T`。失败时，返回 `Throw` 的函数转发原错误，`void` 和 `Async<void>` 函数提前结束。这同样适用于 `task.await()?`。`throw e` 只允许出现在返回 `Throw<T, E>` 的函数体内，且 `e` 必须兼容错误类型 `E`。无返回值的 `main` 完成清理后以退出码 0 结束。需要报告失败时，可用 `match` 处理错误并在返回整数的 `main` 中指定退出码。

只有执行到的 `defer` 才会登记。循环内逐轮登记的清理在退出该循环时逆序执行，函数级清理在函数退出时执行。`defer` 内的 `?` 失败只会跳过本条清理剩余的语句，已登记的其他清理仍会执行，原返回值或错误保持不变。

## 里程碑状态

- **1A 词法器:完成(2026-08-27)。** `src/syntax/Lex.frond`;`frond run -- lex <file>`
  与 `frond debug --stage tokens` 逐字节一致;`tests/scripts/diff_lex.sh`
  语料 408 文件全对齐。
- **1B 语法器:完成(2026-08-28)。** AST 差分全量绿:
  `tests/scripts/diff_ast.sh` 语料 411 文件 = 401 逐字节一致 +
  10 负向文件双侧拒绝对齐(skip 计数;报错文案对齐是后续项)。
  收尾三修:printer AdtD ctor 循环漏增量(死循环)/trailing 哨兵转换被
  批量编辑冲掉(-1 落到 arena 兜底打出 void_lit)/隐式 this 参数
  push 尾插应为 insert(0)(数组拼接修)。

  CLI 的 `parse` 子命令调用 `syntax.Parse.parse_module_text` 构造语法树，
  再由 `syntax.AstPrinter.print_module` 输出规范 S 表达式。
- **本轮引擎修复(全部 89+62+408 回归)**:
  1. pipeline 重排:std/dep 先 populate 再 predeclare(predeclare 时
     构造器值绑定的字段类型不再解析成裸占位符;builtin 保持原序,
     否则负向 for_in_nullable_elems 失守);
  2. lookup_method_idx 上下文解析优先 + 新增按 type_id 的无歧义查找,
     IR dispatch 以 type_id 优先(std 裸名劫持用户同名类型双向修复:
     std.json.Parser 劫持 frondc Parser / 用户 List 遮蔽 std List);
  3. compile_builtin_method_in 模块限定(同名类型跨模块只编 std 赢家、
     用户方法体空占位引发运行期 panic);
  4. 单构造器 ADT 注册顺序:ctor 条目先绑(跨模块裸构造曾拿到空字段
     表,AdtValue 无名,字段读 FieldError);
  5. Module.Ctor 限定零参构造器值(A.KOne 曾编译成 ModuleRef 上的
     field_get,下游非穷尽 match panic)。

## 代码布局

`frondc` 与 Rust 宿主 `core`、标准库 `std` 并列。可移植的存储、原子操作和平台适配分别由 `std/core/mem`、`std/core/atomics` 和 `std/os` 提供。

```text
Frond/frondc/
  Root.toml            工程清单，入口为 src/Main.frond
  src/
    Main.frond         CLI 入口
    memory/            包装逃逸判断与编译器区域钩子
      target/          生成程序执行的策略，含 Regions、Resources、heap/Immix 与 lxr/
    module/            模块加载、清单和标准库 AST 缓存
    syntax/            Lex 词法分析、Ast 节点、Parse 解析、AstPrinter 输出、AstCodec 编解码
      parser/          字面量解析、运算符映射和优先级
    types/             类型定义和类型竞技场
    sema/              Check 检查入口、Infer 递归推断、Mono 单态化
      inference/       约束求解、类型代换、名称查找、流敏感收窄和诊断
    backend/           Back.lower_entry 组织声明收集、原型注册、函数体生成和目标文件输出
      instance/        函数注册表、泛型实例推导和类型重放
      layout/          LLVM 类型映射和聚合值布局
      lower/           Lower 递归生成 IR，其他模块处理转换、数组、字符串、返回值等
      runtime/         运行时原语、区域选择、精确根、写屏障和外部函数声明
```

普通模块通过 `pack.frond` 声明子模块。新增文件时同步更新所在目录的声明，并在使用处
显式导入依赖，例如 `import sema.inference.Solver.{solver_solve}`。
解析器、类型推断和 IR 生成各自保留相互递归的函数，避免子模块反向依赖入口。
修改解析规则时，若新增了影响 AST 的源文件，需将路径加入
[`parser_fingerprint`](src/module/AstDiskCache.frond)，使旧的标准库快照及时失效。

原生后端按声明顺序展开继承字段。继承层次的记录布局带有具体类型标签，基类方法调用
通过标签选择覆写方法。多重继承的次级基类字段访问会按完整对象的实际布局计算偏移，
基类视图仍保留完整对象地址，供引用写屏障和垃圾回收使用。继承的和类型要求构造器顺序
及字段布局兼容，沿用共同的构造器标签和载荷布局。

普通方法调用通过接收者选择覆写实现。`super.m(args)` 静态选择基类方法或当前声明绑定的
trait 默认实现。在子 trait 的默认实现中，`super` 从父 trait 查找，方法体内的 `this`
仍指向具体对象。异步方法在创建任务时保留这一选择。

泛型签名会展开函数和数组类型别名。构造器通过嵌套字段推断类型参数时，同类型的数组
保留共享关系。例如将 `T[][]` 交给泛型记录后，通过原数组替换一行，记录也能读到新行。
块内的记录字段可以引用稍后声明的局部类型，基类和构造器仍按声明顺序处理。

当两个形参共用待推断的类型参数 `T` 时，`pick(5, null)` 和 `pick(null, 5)` 都会推断出
`T = i32?`。此规则只针对 `null` 字面量。已有类型的可空变量仍须遵守普通实参检查。

在包含 `Frond` 和 `tests` 的目录中，可运行以下命令检查原生编译器。

```powershell
python tests/scripts/native_selfhost.py Frond/frondc/out/fronc.exe --host-frond Frond/core/target/release/frond.exe --functional
python tests/scripts/native_memory.py Frond/frondc/out/fronc.exe --full --runtime --rounds 1
python tests/scripts/native_functional.py Frond/frondc/out/fronc.exe --json results.json
```

`native_selfhost.py` 比较第二代和第三代目标文件的 SHA-256 摘要，再用第三代编译器检查自身源码并运行算术测试。
传入 `--host-frond` 后，脚本还会用指定的 Rust 宿主在 `O0` 和 `O2` 下分别运行源码和
`.fndo`，检查除零、移位越界和 `Throw` 传播。也可以用 `.fndo` 替代上例中的原生编译器，
此时必须指定 `--host-frond` 来运行种子。
加上 `--functional` 后，第三代编译器会先在 `O0` 下运行进程、网络和数值回归，再以
`O2` 编译、链接并运行当前平台的完整功能套件。单独运行 `native_functional.py` 时，
可在编译器路径后加项目名和优化级别，例如 `edge_os_proc net_basic cast_f128 std_types_ieee --opt 0`。
脚本会继续检查其余项目，汇总编译失败、
运行失败和平台跳过项。任一项目失败时退出码为 1。修改 Rust 宿主的模式匹配或优化规则后，
请用新宿主重新执行 `frond build`，让 `.fndo` 包含更新后的计算图。

运行 `bash Frond/.github/scripts/native-backend-suite.sh` 可复现 CI 的原生回归测试。
将 `FROND` 设为 Rust 宿主的绝对路径，将 `FRONDC_TOOLCHAIN` 设为当前平台的 LLVM 工具链目录。
各组用例在独立的临时目录编译和运行，测试结束后自动清理目标文件、可执行文件和语法树缓存。

[Sources](src/backend/runtime/Sources.frond) 按平台和功能选择目标模块。自举时从编译器入口定位 `src/memory/target`，从 `--std` 定位所需的标准库文件，逐模块打包。`memory/target` 和标准库的 `internal` 模块只走受限清单，不能加入公共 pack。普通程序使用编译器内嵌的目标源码，和用户代码共用一个 LLVM 模块。

受限目标运行时直接提供 Hex 与 Base64 字节核、xorshift64* 伪随机状态步进和 Unix 纳秒时钟。操作系统入口按可达的 Raw 函数选择性绑定环境变量枚举、修改、用户目录、临时目录和进程接口。可用原生边界用例与 Rust 宿主分别验证目标运行时和宿主值语义。

- `Lib.embed("assets/lib.bin")` 从声明该调用的源文件所在目录读取二进制内容。路径必须是字面量，读取失败会终止编译。Windows 在卸载库时清理临时文件，POSIX 在加载后解除临时文件链接。`Lib.open` 仍在程序运行时解析路径。
- `std.net` 的 TCP、UDP 和 DNS 使用目标系统接口。TCP/UDP 以非阻塞套接字和就绪轮询执行，等待期间调度器会运行同线程的其他协程。DNS 在操作系统线程上调用解析器，并通过共享 Channel 返回地址，让调用线程继续调度任务。绑定端口为 0 时，`local_addr()` 返回系统分配的端口；TCP `accept()` 和 UDP `recv_from()` 返回真实对端地址。Windows 网络程序链接工具链中的 `linkview/libws2_32.a`。
- 原生目标的 SHA-2、X25519、AES-GCM 与 ECDSA P-256/P-384 验签来自标准库的受限 Frond 模块。功能测试覆盖标准向量、篡改拒绝及本地 TLS 1.3 握手。这些实现尚未经过独立密码学审计。

`builtin` 仅承载需要编译器按语言语义识别、验证或降低的原语。宿主 FFI、目标平台 raw 声明和运行时 ABI 位于 `frondc/src/runtime/abi/`。ABI 通过 `host/Platform`、`host/Kernel`、`target/Core`、`target/Platform` 四个嵌入 facade 统一组织，标准库模块自己的私有实现位于对应的 `std/<module>/internal/`。

开发时可将 `FRONDC_RUNTIME` 设为 **Frond 源码根目录**的绝对路径，目录下应同时存在 `std/`、`frondc/src/builtin/`、`frondc/src/runtime/abi/` 和 `frondc/src/`。重新自举后清除该变量，即可使用更新后的内置版本。

表达力探针已转正为功能套件:`tests/functional/expressiveness/`
(七探针含结果与耗时记录,验收口径 RESULT: ALL PASSED)。

## 差分 oracle(Stage 1 的验收发生器)

```sh
# Rust 侧 canonical dump(cli/Dump.rs,格式版本 sema-dump v1):
Frond/core/target/release/frond.exe debug --stage sema <entry.frond>
# frondc 侧须逐字节复现同一输出;reject 用退出码 + stderr 差分。
# tokens/ast 级别已有:debug --stage tokens / ast
# 1A 词法差分:tests/scripts/diff_lex.sh <file...>(Rust tokens vs frondc lex)
```

## 跑套件

```sh
cd tests/scripts && ./run_functional.sh expressiveness
```

## 探针结果(2026-08-27,首跑)

| 探针 | 结果 | 数据 |
|---|---|---|
| arena | PASS | 20 万节点构建 840ms / 索引跳跃遍历 194ms |
| mutate | PASS | 100 万次原地改 1009ms;别名浅共享验证通过 |
| deepmatch | PASS | 递归 ADT + 嵌套 ctor 模式全可用;1500 深 build 14ms / sum 734ms;20 万次分派 1845ms |
| maps | PASS | str 键 5 万 set 10.1s(约 200µs/op,偏慢,见下) |
| strbuild | PASS | 1 万次追加循环 16ms(线性!无 O(n²));Str.repeat 646ms |
| refparam | PASS | 见下:&self 写穿可用,plain &T 参数调不了 |
| recordkey | PASS | record 作 Map 键完全可用(取回 100,len=2) |

### 首跑发现(已修 / 已知)

- **引擎 bug(已修)**:pipeline 级 predeclare 在 populate 之前跑,
  `current_module_name` 为空 → 兄弟用户模块的构造器预绑定铸成裸名
  Adt('Ctx'),与规范化注册键('Mut.Ctx')永不相交,first-wins define
  让陈旧绑定存活 → 兄弟模块内 record 字段访问、递归函数返回用户类型
  全部报错。入口模块(check 内才首 predeclare)与 std(裸名机制)幸免。
  修法:predeclare_declarations 开头镜像 populate 的模块上下文设定
  (ModuleEnv.rs)。87+62 套件回归全绿,A/B 实测无 perf 回归。
- **语言缺口(记录在案)**:普通函数 `fun f(c: &Ctx)` 的 &T 参数声明
  可解析,但调用点 `f(&ctx)` / 裸传 `f(ctx)` 都过不了检查 —— solver
  移植的上下文传递改用"record + &self 方法"或显式返回。
- **性能注意**:Map<str,_> 约 200µs/op,sema 移植的符号表热路径若照此
  会在十万级符号时拖到分钟级 —— frondc 选型时优先 IntMap/句柄键,或
  届时给 Map 上 C 内核。
- Map 复合键(record key)可用,str 追加是线性的 —— 两个原疑点解除。

