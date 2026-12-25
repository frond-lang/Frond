# Stage 4c Rust 宿主退役记录

## 评估结论

Stage 4c 已完成退役验收。`v0.3.0-beta` 已发布，六个平台的原生发行包、常规功能回归、原生后端回归、clean-room 冒烟、native 负向测试和 native-only fixed point 均已通过。发布工作流继续从上一版原生 `fronc` 自举，没有安装或调用 Rust。

Rust 宿主路径已集中到 Linux 维护 job，承担单元测试、负向 parity、差分 oracle 和自举算术对照。`.fndo` 兼容性和 Linux musl 已移到独立的手动维护 workflow，且在 `main` 合入后均已手动通过。`dev` 合入 CI、`main` 晋升 PR CI 和 `main` 合入后的 CI 均已完成远端复验并全绿。

## 已有证据

| 证据 | 状态 | 说明 |
| --- | --- | --- |
| `v0.3.0-beta` 原生发行包 | 已通过 | 六个平台归档和 `.sha256` sidecar 已发布，sidecar 与 GitHub digest 一致 |
| 常规平台 CI | 已通过 | 从匹配平台的原生发行包启动 `fronc`，覆盖功能、后端回归和固定点 |
| clean-room 冒烟 | 已通过 | 解包后清除 `FRONDC_*` 变量，完成编译、链接和运行 |
| 发布工作流 | 已通过 | 从上一版原生发行包自举，不安装 Rust |
| `.fndo` 当前及拒绝 fixture | 已通过 | `main` 手动 workflow 验证当前 schema/ABI 可运行，旧 schema 和旧 ABI 被拒绝，诊断文本受门禁保护 |
| native 负向 runner | 已通过 | CI 原生包执行 86/86 用例；Rust runner parity 在 Linux 维护 job 对照 |
| native-only fixed point | 六平台 CI 已通过 | 从 `v0.3.0-beta` 原生 seed 启动三代自举，第二、三代目标文件固定点一致 |
| native functional suite | 六平台 CI 已通过 | 原生编译器功能项目通过，0 编译失败、0 运行失败、0 跳过 |

相关记录见 [Stage 4 自举计划](BOOTSTRAP_PLAN.md)、[`.fndo` 兼容政策](FNDO_COMPATIBILITY.md)、[PR #8](https://github.com/frond-lang/Frond/pull/8)、[PR #9](https://github.com/frond-lang/Frond/pull/9) 和 [v0.3.0-beta 发布](https://github.com/frond-lang/Frond/releases/tag/v0.3.0-beta)。

## Rust 使用清单

| 用途 | 当前入口 | 评估分类 | Stage 4c 要求 |
| --- | --- | --- | --- |
| Rust 编译器单元测试 | `cargo test --release` | 保留为宿主维护测试 | 已从六平台默认验收矩阵拆到 `Rust host and differential maintenance (Linux x64)` job |
| 负向测试 | `tests/negative/run.sh` | native 为默认验收，Rust 保留 parity | native runner 在发行包和六平台固定点中执行，Rust runner 仅在维护作业对照 |
| 词法、语法、模块加载、类型和语义差分 | `diff_lex.sh`、`diff_ast.sh`、`diff_load.sh`、`diff_tyops.sh`、`diff_sema.sh` | 保留为差分 oracle | 已集中到 `Rust host and differential maintenance (Linux x64)` job，结果不能替代 native 功能验收 |
| `.fndo` 兼容性 | `maintenance-fndo.yml` / `fndo_compatibility.py` | 保留为手动维护作业 | 验证当前 schema/ABI fixture 可运行，并验证旧 schema/ABI 被拒绝；已从默认 CI 移出 |
| 自举算术和 `Throw` 对照 | `native_selfhost.py --native-only`、`native_arithmetic.py` | 已拆分 | 默认固定点、负向和源码自检走 native-only，Rust 对照已移动到维护作业 |
| macOS 原生运行时 compiler builtins | 匹配 `v0.3.0-beta` native seed 中的 `libcompiler_builtins.a` | 已迁移到原生资产 | 发行包包含静态库和许可证，六平台 CI 从已校验的 seed 复制资产，不再安装 Rust |
| Linux musl 功能和负向测试 | `.github/workflows/maintenance-musl.yml` 手动 workflow | 已从默认 CI 移出 | 保留 Rust 宿主覆盖；当前没有 native musl 发行目标 |
| PR 发行包构建检查 | `native-distribution` job 的 `build-native-release.py --seed-fronc` | 已迁移到 native seed | PR 发行包验收不再构建或调用 Rust 宿主 |

## `.fndo` 兼容期裁决

原政策把兼容窗口写成 `v0.2.0-beta` 到 `v0.3.0-beta` 发布前。该时间点已经过去，退役验收记录如下。

- 兼容窗口在 `v0.3.0-beta` 发布时结束，不再对新版本承诺跨版本 `.fndo` 运行。
- 当前 schema 8、ABI v1、357 项 compute function table 的 fixture 继续保留，作为迁移维护门禁。
- Rust 宿主继续接受与当前 schema 和 ABI 完全匹配的 `.fndo`，旧 schema、旧 ABI 和没有迁移链的文件继续拒绝。
- `.fndo` 不进入原生发行包，也不作为发布格式。源码重建仍是唯一受支持的迁移方式。
- 兼容门禁已移到手动 Rust 维护 workflow。发现回归时可以临时恢复默认门禁，但这不重新打开跨版本兼容承诺。

## 退出准入标准

Stage 4c 的最终验收条件和结果如下。

1. 六个平台的默认 CI 不再用 Rust 宿主执行常规功能、原生后端、clean-room、自举固定点或负向验收。
2. 负向测试已经有 native runner，并且退出码、关键诊断和拒绝范围有稳定 fixture。
3. CI 和 Release 默认使用最新已发布的 native seed；`native-distribution` 使用上一版 native seed，PR 发行包构建不再通过 `--host` 拉入 Rust。
4. 自举固定点在 native-only 模式通过，Rust 算术和 `.fndo` 对照单独记录，不阻塞 native 发布路径。
5. Linux musl 已有 native 发行包覆盖，或明确从默认平台矩阵移除并记录为宿主维护作业。Rust musl 检查不在默认平台矩阵运行。
6. `.fndo` 兼容政策、README 和 CI job 名称都明确说明兼容期已结束以及维护范围。
7. 发行工作流继续在无 Rust 环境下完成六个平台打包和发布，并有至少一个 clean-room 解包验收。

## 已完成的实施步骤

### 4c-0 更新 native seed 并移除 PR 发行验收中的 Rust（已完成）

CI 和 Release workflow 已更新到 `v0.3.0-beta` native seed。PR 的 `native-distribution` job 下载 Linux x64 原生发行包，并以 `build-native-release.py --seed-fronc` 构建当前发行包，不再要求 Rust host 构建。

### 4c-1 迁移 native 负向测试（已完成）

native 负向 runner 调用 `fronc check --std`，检查失败状态和 `// EXPECT:` 诊断片段。CI 从 standalone distribution 和六平台 fixed point 生成的原生编译器运行 native runner；Rust runner 留在 Linux maintenance job 做 parity 对照。

### 4c-2 处理 musl（已落地）

已把 Rust musl 功能和负向测试移到手动触发的 `maintenance-musl.yml`，并从默认 CI 删除。当前没有 native musl 发行目标，Rust musl 覆盖作为独立维护作业保留。

### 4c-3 收缩 Rust 默认矩阵（已落地）

Rust 单测和差分 oracle 已集中到 `Rust host and differential maintenance (Linux x64)`，`.fndo` 兼容性已移到 `maintenance-fndo.yml`，默认平台矩阵只保留 native compiler 验收。保留手动入口，便于宿主变更时重新生成 `.fndo` 并运行完整对照。

### 4c-4 复验并关闭阶段（已完成）

已在 `dev`、晋升 PR、`main` 及完成记录 PR 上完成完整 CI 复验，核对六个平台、standalone 发行包、clean-room、native 负向套件和 native-only fixed point。`.fndo` 与 musl 手动维护 workflow 也在 `main` 通过。结果和保留的维护边界见下方最终判定。

## 风险和回滚

- native 负向诊断若出现文案或位置差异，使用语义类别、退出码和关键片段判定，不将完整诊断文本视为兼容协议。
- Linux musl 没有 native 发行目标，当前由单独的 Rust 宿主维护 workflow 覆盖。新增 native musl 发行目标时，应另行增加原生发行包和验收矩阵。
- seed 与当前提交不一致时，固定点可能把 seed 差异误判为编译器回归。继续记录 seed 来源 tag、目标三元组和 manifest 校验结果。
- `.fndo` 当前 schema/ABI 维护门禁失败时，修复 fixture 或宿主兼容路径。跨版本兼容承诺已经结束，若要变更该政策需同步更新兼容文档和 fixture。

## 当前判定

**Stage 4c 已完成，Rust 宿主已从常规发行验收路径退役。**

最终证据如下。

- `dev` 合入提交 `1cd9e42f` 的 CI run [51793807005](https://github.com/frond-lang/Frond/actions/runs/51793807005) 为 8/8 全绿。
- `dev` 到 `main` 的 PR #11 [51797929450](https://github.com/frond-lang/Frond/actions/runs/51797929450) 为 8/8 全绿，并已合入 `main`，合并提交为 `d9056c06`。
- `main` 合入后的 CI run [51801846134](https://github.com/frond-lang/Frond/actions/runs/51801846134) 和最终记录提交 CI run [51819001795](https://github.com/frond-lang/Frond/actions/runs/51819001795) 均为 8/8 全绿。
- `main` 上手动 `.fndo` 维护 run [51801969627](https://github.com/frond-lang/Frond/actions/runs/51801969627) 通过。
- `main` 上手动 Linux musl 维护 run [51802018689](https://github.com/frond-lang/Frond/actions/runs/51802018689) 通过。

CI/Release seed 已更新到 `v0.3.0-beta`，PR 发行包已移除 `--host` 构建路径，默认固定点走 `--native-only --negative`。六平台平台作业已关闭 Rust host 构建，macOS compiler builtins 改为从匹配的 native seed 复制。`.fndo` 兼容窗口在 `v0.3.0-beta` 发布时结束，当前 schema/ABI 维护仍保留为手动作业。Stage 4c 的常规验收路径已完成退役，Rust 单测、差分 oracle、`.fndo` 和 musl 维护仍作为明确的维护能力保留。
