# 标准库能力与 frondc 组装

**已实施，2026-12-14。** 标准库提供可复用的能力，编译器决定对象布局、使用时机和回收策略。顶层 `frondc/runtime` 已撤销。下文的 `core` 特指 `std/core`。仓库中的 `core/` 是 Rust 宿主。内存算法、约束和测量见[原生内存架构](MEMORY_ARCHITECTURE.md)。

## 如何判断一段代码的归属

| 需要知道的事情 | 归属 | 例子 |
| --- | --- | --- |
| 指令、外部符号或平台 ABI | [std/builtin](../std/builtin/) 各领域的 `Raw.frond`，后端负责绑定 | 地址读写、原子比较交换、申请和释放原始存储、启动线程 |
| 尺寸、对齐、字缓冲区或与平台无关的算法 | [std/core](../std/core/) | 对齐、游标分配、位图扫描、页链、迭代、排序 |
| 操作系统、句柄、管道、编码或文件协议 | [std/os](../std/os/)、[std/io](../std/io/) 等领域包 | 进程参数、环境、等待、线程唤醒、控制台、错误转换 |
| 任务边界、对象头、根帧、回收轮次或目标布局 | [frondc/src](src/) | 何时销毁页链、哪些边要记录、哪些对象可迁移、如何插入安全点 |

例如，连续覆盖同一个引用槽五万次时，[WordBuffer](../std/core/mem/internal/WordBuffer.frond) 只管理缓冲区的容量和寿命。[Work](src/memory/target/lxr/Work.frond) 决定只保存第一次覆盖前的值，[Lxr](src/memory/target/lxr/Lxr.frond) 决定何时对最终值增计数、何时把原值交给后台递减。修改日志策略不需要改动标准库。

## 源码结构

```text
Frond/
  std/
    builtin/
      address/  atomics/  handles/  thread/  process/   目标程序原语
      io/  os/  mem/  str/  time/  …                   普通标准库原语
    prelude/modules.frond             默认可见模块导入声明
    core/
      mem/
        Mem.frond                     原有数组操作
        Layout.frond                  无分配的对齐与溢出检查
        internal/
          Storage.frond               原始存储申请和失败处理
          Bump.frond                  推进给定区间的游标
          Arena.frond                 页链、小中对象游标、整区释放
          Bitmap.frond                位图查找
          WordBuffer.frond            显式预留、增长、截断、释放
      atomics/internal/Word.frond     acquire、release、CAS、fetch_add
      error/  iter/  reflect/  sort/  基础协议、错误和算法
      types/  str/  fmt/  hash/       数值、字符串、格式化和哈希
    os/
      Proc.frond                      公共进程接口、参数及错误转换
      internal/
        process/                      创建、参数编码、管道、等待和捕获
        thread/                       Windows 事件、POSIX 条件变量
        handles/                      Windows 句柄关闭与等待
    io/                               控制台、Reader、Writer 和文件系统
    collections/                      托管容器及 HashIterator
  frondc/src/
    memory/
      Escape.frond                    编译期间的包装逃逸分析
      Region.frond                    编译器的任务与词法生命周期钩子
      target/
        Regions.frond                 用 Arena 组装线程本地的三个区域
        heap/Immix.frond              对象头、块与行、分配和复用
        lxr/
          Lxr.frond                   RC 轮次、预算、交接与关闭
          Work.frond                  首次写入日志
          Trace.frond                 SATB、记忆集、追踪与迁移
          Parallel.frond              并行增计数与晋升
          Worker.frond                派发回收任务、同步回退和退出
        Resources.frond               Lib、ForeignFn 包装和资源控制块
    backend/
      layout/  lower/                 目标布局与表达式生成
      runtime/                        根帧、屏障、原语绑定、模块选择和打包
```

`memory/target` 下的函数在生成的程序中执行。`backend/runtime` 在编译期间执行。普通程序默认选用 LXR，自举编译器选用 Region。两条路径都只执行一次 `native`，同一入口只生成一个 LLVM 模块和一个目标文件。

## core 的依赖规则

1. **不分配的基础操作**只用标量及必要的底层原语。比如 [Layout](../std/core/mem/Layout.frond) 拒绝非法对齐及溢出，长度为零时仍保留一个对齐单位。
2. **显式存储管理**由调用者持有状态，负责释放。[Arena](../std/core/mem/internal/Arena.frond) 可以销毁全部页，编译器决定在解析结束、解析失败或任务切换的哪个时刻执行。页内地址不能单独释放。
3. **普通公共库**可以使用托管对象。比如 `StringBuilder` 可以分配新数组，回收器不能在自身执行过程中调用这种操作。只有列入目标清单并通过受限检查的子集可以由回收器调用。

core 不反向依赖 collections、os、io 或编译器。依赖容器内部结构的迭代器放在 collections。平台编码和系统对象由 os 或对应领域管理。LLVM 句柄、根帧、对象头和回收调度保留在编译器内。

## builtin 与默认可见性

[普通标准库清单](../core/src/module/StdlibEmbed.rs) 包括 17 个 builtin 文件、3 个默认模块和 112 个其他标准库文件。目标专用的 Raw、`internal` 和 `memory/target` 走独立清单，不通过公共 pack 导出。

- `builtin` 目录只保留 `Raw.frond` 和需要的 `pack.frond`。原语权限由清单、模块身份和绑定签名决定。用户同名函数按用户定义解析。
- [prelude 模块声明](../std/prelude/modules.frond) 只包含通用错误协议和值，以及迭代协议。Console I/O、排序和领域错误由使用方显式导入。[Reflect 模块](../std/core/reflect/Reflect.frond) 声明 `Type` 和 `Value` 协议，`.repr()`、`.type_name()` 等方法由编译器内建。Rust 构建脚本和 [StdPaths 生成器](../../tests/scripts/gen_std_paths.py) 共同读取该文件。显式导入同一模块时复用声明和类型身份。
- [通用错误](../std/core/error/) 留在 core，格式化、IO、OS、时间、JSON 与 FFI 错误分别跟随所属接口。[迭代](../std/core/iter/) 和[反射](../std/core/reflect/) 提供基础协议。[排序](../std/core/sort/Sort.frond) 使用 Frond 泛型堆排序，原生后端按元素类型实例化。Rust 宿主对适用的标量数组提供直接排序操作，保留比较器及其他类型的 Frond 路径。
- 两个加载器阻止程序直接或间接导入保留路径。普通源码不能通过别名、标准库同名文件、目录回退或缓存授予自己原语权限。标准库私有函数在导入和引用处参与检查。

Rust 宿主用 [ffi/host](../core/src/ffi/host/) 中的 C 适配实现部分 `@extern("C")` 声明。原生编译依赖 Frond 模块、后端原语和目标系统 ABI，无需生成或编译额外的 C、Python 或 LLVM IR 源文件。加入线程操作后，宿主计算函数表由 352 项增至 357 项，旧版 `.fndo` 需要用新宿主重新构建。

## 加载、校验和发布

[Sources](src/backend/runtime/Sources.frond) 按 Region、托管堆、进程功能与目标平台选择模块。自举时从入口定位 `src`，从 `--std` 定位标准库。编译器内嵌目标平台、ABI 与生成模式、模块标识、源码及 FNV 指纹。依赖关系写在模块自己的选择性导入中。指纹用于发现记录不一致，开发覆盖目录需由开发者信任。

[TargetModules](src/backend/runtime/TargetModules.frond) 单独解析各文件并保留原始位置，先预声明签名及带类型的标量全局，再解析显式导入，允许相互引用的回收阶段使用各自的命名空间。它检查每个选中模块的声明、语句、表达式及调用。无隐式托管分配、未知调用、间接调用或泛型实例。独立语义环境和函数表防止复用已插桩的函数体。[Primitives](src/backend/runtime/Primitives.frond) 绑定原语及需要的导出入口。可达定义直接写入应用的 LLVM 模块。

普通发布使用内嵌版本。开发时可将 `FRONDC_RUNTIME` 指向含 `std/` 和 `frondc/src/` 的 **Frond 源码根**。修改目标源码后重新自举，发布前清除覆盖变量，验证内置版本与当前源码生成的 IR 一致。

## 新增模块时的检查

- 对普通模块，更新领域包声明和普通清单。只有确需默认可见的模块才加入 prelude。在工作区根运行 `python tests/scripts/gen_std_paths.py`，重新构建 Rust 宿主。
- 对目标私有模块，更新 [Sources](src/backend/runtime/Sources.frond) 的功能分组和选择性导入。引入新原语时同步检查所属模块、源签名和目标 ABI。
- [回归脚本](../../tests/scripts/native_memory.py) 覆盖两条编译路径的名称解析、分离目录、缓存、目标限制、Arena 与 LXR 契约。[自举检查](../../tests/scripts/native_selfhost.py) 比较第二、三代目标文件。完整命令和实测结果见[内存架构](MEMORY_ARCHITECTURE.md)。额外原生用例覆盖数据原语、进程环境变量和循环条件中的可变引用。

目标清单按可达入口绑定数据与进程接口。编码和伪随机实现保留在受限 Frond 目标模块中，原生调用以字节指针与显式长度传递缓冲区。环境变量列表分别使用 POSIX 环境指针表和 Windows UTF-16 快照，并通过统一的 UTF-8 输出缓冲区返回。
