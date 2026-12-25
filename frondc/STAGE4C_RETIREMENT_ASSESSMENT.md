# Stage 4c Rust 宿主退役评估

## 评估结论

Stage 4c 已进入评估阶段，当前不能标记为完成。`v0.3.0-beta` 已发布，六个平台的原生发行包、常规功能回归、原生后端回归和 clean-room 冒烟均已通过。发布工作流也已经完全使用上一版原生 `fronc`，没有安装或调用 Rust。

默认 CI 仍有几条路径直接依赖 Rust 宿主。它们承担单元测试、负向测试、差分 oracle、`.fndo` 兼容性、自举算术对照，以及 Linux musl 的功能和负向测试。因此目前适合进入退役评估，尚不满足“`fronc` 成为默认唯一编译器”的最终条件。

## 已有证据

| 证据 | 状态 | 说明 |
| --- | --- | --- |
| `v0.3.0-beta` 原生发行包 | 已通过 | 六个平台归档和 `.sha256` sidecar 已发布，sidecar 与 GitHub digest 一致 |
| 常规平台 CI | 已通过 | 从匹配平台的原生发行包启动 `fronc`，覆盖功能、后端回归和固定点 |
| clean-room 冒烟 | 已通过 | 解包后清除 `FRONDC_*` 变量，完成编译、链接和运行 |
| 发布工作流 | 已通过 | 从上一版原生发行包自举，不安装 Rust |
| `.fndo` 当前及拒绝 fixture | 本地已通过 | 当前 schema/ABI 可运行，旧 schema 和旧 ABI 被拒绝，诊断文本受门禁保护 |

相关记录见 [Stage 4 自举计划](BOOTSTRAP_PLAN.md)、[`.fndo` 兼容政策](FNDO_COMPATIBILITY.md)、[PR #8](https://github.com/frond-lang/Frond/pull/8)、[PR #9](https://github.com/frond-lang/Frond/pull/9) 和 [v0.3.0-beta 发布](https://github.com/frond-lang/Frond/releases/tag/v0.3.0-beta)。

## Rust 使用清单

| 用途 | 当前入口 | 评估分类 | Stage 4c 要求 |
| --- | --- | --- | --- |
| Rust 编译器单元测试 | `cargo test --release` | 保留为宿主维护测试 | 从六平台默认验收矩阵拆到独立的手动或定期维护作业 |
| 负向测试 | `tests/negative/run.sh` | 迁移到 native 负向套件 | 使用发行包执行检查，固定退出码和诊断契约后再移除默认 Rust 入口 |
| 词法、语法、模块加载、类型和语义差分 | `diff_lex.sh`、`diff_ast.sh`、`diff_load.sh`、`diff_tyops.sh`、`diff_sema.sh` | 保留为差分 oracle | 保持独立作业，结果不能替代 native 功能验收 |
| `.fndo` 兼容性 | `fndo_compatibility.py` | 保留为迁移维护作业 | 继续验证当前 artifact 和旧 schema/ABI 拒绝，维护窗口结束后改为手动或定期运行 |
| 自举算术和 `Throw` 对照 | `native_selfhost.py --host-frond`、`native_arithmetic.py` | 拆分 | 固定点和源码自检保留 native-only 路径，Rust 对照移动到 oracle 作业 |
| Linux musl 功能和负向测试 | `linux-musl` job | 迁移或降级 | 提供 native musl 发行包后迁移，否则移出默认矩阵并保留为 Rust 宿主维护作业 |
| PR 发行包构建检查 | `native-distribution` job 的 `build-native-release.py --host` | 迁移到 native seed | 使用 `--seed-fronc`，避免 PR 发行包验收重新依赖 Rust |

## `.fndo` 兼容期裁决

原政策把兼容窗口写成 `v0.2.0-beta` 到 `v0.3.0-beta` 发布前。该时间点已经过去。评估采用以下口径。

- 兼容窗口在 `v0.3.0-beta` 发布时结束，不再对新版本承诺跨版本 `.fndo` 运行。
- 当前 schema 8、ABI v1、357 项 compute function table 的 fixture 继续保留，作为迁移维护门禁。
- Rust 宿主继续接受与当前 schema 和 ABI 完全匹配的 `.fndo`，旧 schema、旧 ABI 和没有迁移链的文件继续拒绝。
- `.fndo` 不进入原生发行包，也不作为发布格式。源码重建仍是唯一受支持的迁移方式。
- 兼容门禁在 Stage 4c 完成前保留在 CI。完成后移到手动或定期的 Rust 维护作业，除非发现回归需要临时恢复默认门禁。

## 退出准入标准

Stage 4c 只有在以下条件全部满足后才能标记完成。

1. 六个平台的默认 CI 不再用 Rust 宿主执行常规功能、原生后端、clean-room、自举固定点或负向验收。
2. 负向测试已经有 native runner，并且退出码、关键诊断和拒绝范围有稳定 fixture。
3. `native-distribution` 使用上一版 native seed，PR 发行包构建不再通过 `--host` 拉入 Rust。
4. 自举固定点在 native-only 模式通过，Rust 算术和 `.fndo` 对照单独记录，不阻塞 native 发布路径。
5. Linux musl 已有 native 发行包覆盖，或明确从默认平台矩阵移除并记录为宿主维护作业。仅保留一个默认 Rust musl job 不满足退役条件。
6. `.fndo` 兼容政策、README 和 CI job 名称都明确说明兼容期已结束以及维护范围。
7. 发行工作流继续在无 Rust 环境下完成六个平台打包和发布，并有至少一个 clean-room 解包验收。

## 建议的实施顺序

### 4c-1 先拆分验收边界

新增 native 负向 runner，保留现有 Rust 负向套件作为对照。将固定点脚本拆为 native-only 主路径和可选 Rust parity 路径，并让默认 CI 只阻塞前者。

### 4c-2 清理发行包构建路径

把 `native-distribution` 的 `--host` 改为 `--seed-fronc`，用已发布的 native seed 生成 PR 包。该作业应继续检查 manifest、解包目录、无 `FRONDC_*` 环境以及生成程序的运行结果。

### 4c-3 处理 musl

优先评估 native musl 发行包的工具链和发布资产。若本阶段不扩展发行目标，就把当前 Rust musl 作业移到独立维护 workflow，并在默认 CI 中删除它对 Stage 4c 的阻塞关系。

### 4c-4 收缩 Rust 默认矩阵

完成前述迁移后，把 Rust 单测、差分 oracle 和 `.fndo` 兼容作业集中到独立 job。默认平台矩阵只保留 native compiler 验收。保留一个手动入口，便于宿主变更时重新生成 `.fndo` 并运行完整对照。

### 4c-5 复验并关闭阶段

在开发分支和主分支各完成一次完整 CI，核对六个平台、发行包、clean-room、native 负向套件和 native-only fixed point。将结果和失败回滚点记录到本文件后，再把 Stage 4c 标为完成。

## 风险和回滚

- native 负向诊断可能和 Rust 宿主存在文案或位置差异。迁移前应固定语义类别、退出码和关键片段，避免把完整文案误当成兼容协议。
- 移除 Rust musl job 可能降低静态链接覆盖。只有在 native musl 覆盖或明确的维护作业记录就位后才可移除默认门禁。
- native seed 与当前提交不一致时，固定点可能把 seed 差异误报为编译器回归。每个 seed 都必须记录来源 tag、目标三元组和 manifest 校验结果。
- 发现 `.fndo` 兼容回归时，可以临时恢复兼容 job 阻塞发布。恢复不等于重新打开跨版本兼容承诺，必须同时更新政策和 fixture 记录。

## 当前判定

**Stage 4c 评估中，退役未获准。**

已满足原生发行和 clean-room 基础条件。剩余阻塞项是默认 CI 中仍存在 Rust 负向路径、Rust musl 路径、PR 发行包的 `--host` 构建路径，以及尚未拆分的 Rust parity 对照。完成这些迁移或明确降级后，才能进入最终退役复验。
