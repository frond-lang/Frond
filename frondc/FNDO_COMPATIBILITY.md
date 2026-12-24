# `.fndo` 兼容政策

## 定位

`.fndo` 是 Rust 宿主使用的历史内部构建产物。原生 `fronc` 发行包不包含
`.fndo`，也不把它作为跨版本发布格式。新项目和发行验收应使用
`fronc native` 生成目标文件和可执行文件。

## 当前基线

- solidify schema 为 **8**。
- 运行时 ABI 的 compute function table 为 **357** 项。
- 当前 Rust 宿主只保证 schema 和 ABI 同时匹配的 `.fndo` 可以加载。
- 旧 schema、旧 ABI 和缺少迁移链的文件会被拒绝，必须从源码重新构建。

## 兼容窗口

从 `v0.2.0-beta` 到下一个原生发行里程碑 `v0.3.0-beta` 期间，Rust 宿主继续
提供 `.fndo` 的构建和运行能力。这个窗口用于以下用途：

1. 运行现有开发者手中的 `.fndo`，直到它们被源码重建。
2. 保留一条 CI 兼容作业，验证当前 schema、ABI 和错误诊断。
3. 以 Rust 宿主作为差分测试 oracle，比较原生编译器的语义和运行结果。

兼容窗口不承诺不同 schema 或 ABI 之间的自动迁移，也不承诺未来原生发行包
可以直接执行 `.fndo`。修改 schema、ABI 或 compute function table 后，必须重新
执行 `frond build`。

## 退出条件

在 `v0.3.0-beta` 发布前，Stage 4c 需要同时满足：

- 六个平台的常规功能回归、原生后端回归和发行包 clean-room 冒烟都从原生
  `fronc` 启动。
- Rust 宿主只剩 `.fndo` 兼容作业和差分 oracle，不再是常规发布或功能回归的
  编译器。
- 有一份保留的 `.fndo` 兼容 fixture 和 CI 门禁，能证明当前 schema/ABI 的拒绝
  诊断稳定。
- 从干净目录解包发行物后，不安装 Rust、不设置 `FRONDC_*` 变量，也能完成
  编译、链接和运行。

达到这些条件后，新的发布和开发文档不再推荐 `.fndo`。Rust 宿主可以从默认
CI 矩阵移除，兼容代码是否继续保留由单独的版本迁移计划决定。

## CI 口径

`.fndo` 兼容作业允许使用 Rust。原生功能作业必须使用匹配目标的发行包，且
显式传入该包中的 `std/` 和工具链。两类作业的结果分别记录，不能用 Rust
宿主通过来替代原生发行包验收。
