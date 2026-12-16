# 当前实现状态快照

> 当前补强验证日期：2026-12-16。下方历史快照保留原有日期和证据边界。

## 当前补强（2026-12-16）

- 已新增 `collision.overlap_2d`、`ui.label`、`ui.button`、`ui.click`，注册表共 80 个能力。
- 已修复单步最后一帧、RPC EOF、CLI 结构化错误与 null、JS 数组和省略参数，并补充回归测试。
- `pure check` 检查脚本语法和时间字段。`pure test` 运行指定更新次数，并隔离执行 `tests/` 中的脚本。
- 新增 `pure mcp --session` 共享世界，`--session --headless` 使用离屏 GPU；`app.quit` 在响应后按指定退出码结束会话。
- 六套示例及模板包含相机、场景、交互 UI 和玩法测试。六个示例无渲染测试和两套 TS 严格类型检查已通过。
- macOS arm64 实测 `cargo fmt --check`、`cargo check --offline --workspace --all-targets`、`cargo clippy --offline --workspace --all-targets -- -D warnings` 和 `cargo test --offline --workspace` 通过。非 GPU 测试 109 项通过，另外 2 项 GPU 测试默认忽略。
- `cargo test --offline --workspace --test frame_loop -- --ignored --test-threads=1` 的 2D、3D 截图断言通过。两种示例的离屏截图和 2D 窗口截图已实测，MCP 离屏会话截图通过。
- 六套示例和六套新建项目均通过 `pure check` 与 `pure test`。两套 TS 示例及测试脚本经 `tsc --strict` 检查。
- 尚未在 Windows 实机复验。窗口实际键鼠点击尚未自动化验证，按键注入、按钮激活和玩法逻辑已在无渲染测试中验证。

下文保留 2026-12-15 历史快照。

## 1. 总览

| 区域 | 状态 | 说明 |
|---|---|---|
| `pure_spec` | **已验证（部分）** | 注册表、错误、RPC 消息类型可构建；`cargo test -p pure_spec --lib` 通过 11 个测试 |
| `pureengine` 基础层 | **已验证** | 实体、反射、类型索引、项目、日志；`cargo test -p pureengine --lib` 41 通过（含契约+行为测试） |
| `pureengine` 帧循环/RPC/截图/事件 | **已验证** | 三种模式、暂停/单步、帧上限、退出截图、Pending 串行；no_render 2 测试 + GPU headless 2 测试（`--ignored`，含截图像素主色断言：2D 中心均值 / 3D 蓝簇）通过 |
| Capability 注册 | **已验证** | 76 个能力全部注册（含 `audio.*`、`script.*`）；契约测试校验全部示例对 Schema、组完整性与重名 |
| Lua 宿主 | **已验证** | mlua 5.4 每文件独立 VM；`cargo test -p pureengine_lua` 4 通过（init/update、错误折叠、沙箱、超时） |
| JS/TS 宿主 | **已验证** | QuickJS + oxc 类型剥离；`cargo test -p pureengine_js` 7 通过（TS 剥离、模块导入、实体对象、错误折叠、沙箱、超时） |
| CLI `pure` | **已验证** | 全部子命令（caps/describe/schema/guide/init/check/run/call/eval/test/types/mcp）；`cargo test -p pureengine_cli` 8 通过；stdio RPC 与 MCP 有冒烟 |
| MCP | **已实现（最小）** | stdio JSON-RPC：initialize/tools/list/tools/call，元工具+截图/查询/求值专工具，Schema 与能力同源；会话与引擎同进程一次性调用 |
| 示例与模板 | **已验证** | `examples/hello_{2d,3d}_{lua,js,ts}` 六示例 `pure check`+`pure test` 全过；`pure init` 脚手架 |
| CI | **已配置（三平台）** | `.github/workflows/ci.yml`：ubuntu/macos/windows 矩阵 × fmt(仅 ubuntu)/clippy(-D warnings)/全量测试/示例冒烟；Windows 兼容已由 `x86_64-pc-windows-gnu` 交叉编译 + clippy `-D warnings` 实证（2026-12-15），GPU 测试仍本地 `--ignored` |

## 2. 已验证内容

截图像素主色断言（2026-12-15 补强，GPU 机实测）：

- 2D 红 sprite：中心窗均值实测 `[255,0,0]`，断言 `±16`。
- 3D 蓝立方体（`#4488ff`）：面色实测约 `(102,155,236)`、bbox x52–75/y35–62；断言中心窗蓝主导簇 ≥100 像素且均值蓝主导。过程中暴露并修复 `MeshMaterial3d` 在 headless 下的组件 id 注册缺口（`register_world_components` 三模式统一注册），修复前 spawn 直接被拒、截图全为背景色 `(43,44,47)`。

### 2.1 `pure_spec`

已验证通过的命令：

```bash
cargo test -p pure_spec --lib
# 11 passed
```

覆盖：

- 错误码的 JSON-RPC 映射；
- 错误 JSON 往返；
- 近似能力名建议；
- 类型化注册与调用；
- 参数错误路径；
- 注册表 Schema 文档；
- handler panic 转 `INTERNAL`；
- RPC 请求/通知解析与单行响应。

### 2.2 基础模块的既有单测草稿

以下模块的单测已随 `cargo test -p pureengine --lib`（41 通过）一并验证：

- `entity_id`
- `reflect_json`
- `type_index`
- `project`
- `log_buffer`
- `script_components`
- `runtime_assets`
- `assets`
- `screenshot`（纯内存图像预览逻辑）

历史记录显示基础层曾有 22 个单测通过；该记录对应接入新模块之前的快照，后续恢复时必须重跑并更新本节。

## 3. 已验证范围（2026-12-15 复核轮）

本轮以当前工作区实跑命令为准（macOS arm64，无 GPU）：

```bash
cargo fmt --check                                             # 通过
cargo check --workspace --all-targets                         # 通过
cargo clippy --workspace --all-targets -- -D warnings         # 通过
cargo test -p pure_spec                                       # 11 passed
cargo test -p pureengine --lib                                # 41 passed
cargo test -p pureengine --test frame_loop                    # 2 passed, 2 ignored (GPU)
cargo test -p pureengine_lua                                  # 6 passed
cargo test -p pureengine_js                                   # 10 passed
cargo test -p pureengine_cli                                  # 8 passed
cargo test -p pureengine --test frame_loop -- --ignored       # 本机: Unable to find a GPU（环境限制）
pure caps                                                     # 76 capabilities
pure --project examples/hello_* check/test --json             # 六示例全过
```

已验证：三模式帧循环（no_render 路径）、暂停/单步、Pending 串行、退出截图的
no_render 拒绝路径、76 能力注册与 Schema 示例校验（`validate_examples` 在
`pure_spec` 与 `caps::mod` 测试中实际调用）、Lua/JS 宿主（隔离/沙箱/超时/错误折叠）、
CLI 全子命令与 MCP `initialize/tools/list/tools/call` 端到端、`.d.ts` 字段级精度
与 tsc 正反例、项目模板往返、权限标签解析。

历史“当前编译阻塞”清单（Bevy 0.20 路径、资源 trait、`LogPlugin` 等）已随
M1–M5 适配全部消除，保留于 git 历史，不再作为当前状态。

## 4. 已知差距与未验证项

| 编号 | 项 | 状态 |
|---|---|---|
| G-01 | GPU headless 2D/3D 截图测试（`--ignored`，含像素主色/蓝簇断言） | 代码与断言存在；2026-12-15 此审计机无 GPU（`Unable to find a GPU`），像素断言未经本机复验；托管 CI 无 GPU，靠本地 GPU 机运行 |
| G-02 | Windows CI 腿运行时行为 | 已由 `x86_64-pc-windows-gnu` 交叉编译 + clippy `-D warnings` 实证；真实 Windows runner 运行时仍待该腿每次 push 验证 |
| G-03 | 脚本内存上限、热重载专项测试 | ✅ 已关闭（2026-12-15 本轮）：Lua/JS 内存上限正反例（超限折叠为脚本错误+引擎存活，小分配通过）+ JS `reload_changed`（未变更=0/变更=1/新代码标记恰运行一次）；反假绿已验：临时禁用两处 `set_memory_limit` 后新测试真实 FAIL（`.zhuye/evidence/mutant-*.log`），恢复后全绿 |
| G-04 | `pure types` 非 featured / 脚本组件字段精度 | ✅ 大部关闭（2026-12-15）：全部组件字段级生成（186 个具名成员，枚举联合+嵌套一层内联），tsc 正反例 18 例、fixture 逐字节一致；残余边界：脚本组件索引签名、深度第 3 层 `unknown`（107 处，见 `docs/evidence/2026-12-15-audit.md`）|
| G-05 | 截图像素金图比对 | 未做逐像素比对，容差按实测标定（可能跨驱动漂移） |
| G-06 | M6 扩展（物理/UI便捷能力/WebSocket/打包导出） | 未规划实现，README §12 范围外 |

## 5. 已关闭不一致（原 S-01…S-08）

| 编号 | 原问题 | 处置 |
|---|---|---|
| S-01 | README 仍把已落地组标“规划/未验证” | 已同步 §5.1 为 ✅ 12 组（2026-12-15 审计轮） |
| S-02 | `script.reload` 无能力组 | 已实现 `caps/script.rs`（含 reload），8 个 `script.*` 能力注册 |
| S-03 | `log.errors` 去留 | 确认为正式能力（与 `log.tail` 分工） |
| S-04 | `app.screenshot` 两段式结果 | 已在能力描述与 Schema 声明（即时 `{status:pending}`，RPC 最终响应 `ScreenshotInfo`）；`app.rs:406` |
| S-05 | Session 与 ScriptHub 双份错误 | D-08 已关闭：Session 为权威，hub deque 仅暂存 |
| S-06 | `TestCtx` 无使用者 | 已被 `caps::mod`、Lua、JS、CLI 测试实际使用 |
| S-07 | `validate_examples` 无调用 | 已在全注册表契约测试中调用（`pure_spec` + `caps::mod`） |
| S-08 | 脚本组件拼写启发式误判 | 仍为已知启发式风险，阈值评审列入 G-04 相邻项（非阻塞） |

## 6. 后续建议顺序

1. 在 GPU 机器复跑 `--ignored` 两测试并保存输出（关闭 G-01 的本机复验缺口）；
2. ~~补脚本内存上限与热重载测试（G-03）~~ 已完成（2026-12-15 本轮）；
3. ~~提升非 featured 组件 `.d.ts` 精度（G-04）~~ 已完成（残余深层回退见 G-04）；
4. M6 另行立项评审（物理/导出等），不预先扩范围。

在下一里程碑评审前，不应以“先让它编译”为由改变 Capability 公开形状；
公开契约变更须走 `docs/evolution.md` 分级。
