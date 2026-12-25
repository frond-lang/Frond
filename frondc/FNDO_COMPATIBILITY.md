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

兼容窗口从 `v0.2.0-beta` 开始，并在 `v0.3.0-beta` 发布时结束。该版本已经
发布。窗口内 Rust 宿主提供 `.fndo` 的构建和运行能力，主要用于：

1. 运行现有开发者手中的 `.fndo`，直到它们被源码重建。
2. 保留一条 CI 兼容作业，验证当前 schema、ABI 和错误诊断。
3. 以 Rust 宿主作为差分测试 oracle，比较原生编译器的语义和运行结果。

兼容窗口不承诺不同 schema 或 ABI 之间的自动迁移，也不承诺原生发行包可以直接
执行 `.fndo`。修改 schema、ABI 或 compute function table 后，必须重新执行
`frond build`。

窗口结束后，Rust 宿主仍接受与当前 schema 和 ABI 完全匹配的 `.fndo`，并由手动
维护 workflow 覆盖。该延续只表示当前格式的维护能力，不构成跨版本兼容承诺。

## 退役验收记录

Stage 4c 已于 2026-12-25 完成。六个平台的常规功能回归、原生后端回归、发行包
clean-room 冒烟、native 负向测试和 native-only fixed point 均已通过。Rust 宿主
已从常规发布与功能验收路径移出，保留单测和差分 oracle。当前 schema/ABI fixture
和旧格式拒绝门禁由手动维护 workflow 检查。干净目录解包后的原生编译、链接和运行
也已在 CI 验证。

分支与 workflow 的完整验收结果见
[`STAGE4C_RETIREMENT_ASSESSMENT.md`](STAGE4C_RETIREMENT_ASSESSMENT.md)。

新的发布和开发文档不再推荐 `.fndo`。Stage 4c 退役验收期间，`.fndo` 兼容门禁已从
默认 CI 移到 [`maintenance-fndo.yml`](../.github/workflows/maintenance-fndo.yml)。
兼容代码的删除与否由单独的迁移计划决定。

## CI 口径

`.fndo` 兼容作业允许使用 Rust。原生功能作业必须使用匹配目标的发行包，且
显式传入该包中的 `std/` 和工具链。两类作业的结果分别记录，不能用 Rust
宿主通过来替代原生发行包验收。`.fndo` 兼容检查由手动维护 workflow 运行，不阻塞
默认 native 发布路径。
