# 当前实现状态快照

> 本文件是**唯一现行口径**：其余文档中的状态表述（能力数、测试数、徽章）均须与本表对齐，不得另行手抄计数。
> 证据档位：V0 非 GPU 自动化（托管 CI 可复现）/ V1 GPU 具名机器（注明日期与 commit）/ V2 Windows 实机。能力数以 `pure caps` 输出为准。

## 当前快照（2026-12-16，macOS arm64）

| 区域 | 状态 | 证据 |
|---|---|---|
| `pure_spec` | 已验证 [V0 非GPU CI] | `cargo test -p pure_spec --lib` 通过（注册表/错误/RPC） |
| `pureengine` 基础层 | 已验证 [V0 非GPU CI] | `cargo test -p pureengine --lib` 通过（含契约+行为测试） |
| 帧循环/RPC/截图/事件（既有基线） | 已验证 [V0 非GPU CI]（no_render） | `cargo test -p pureengine --test frame_loop` 通过子集；GPU 两测试 `--ignored` 见下行 |
| GPU headless 2D/3D 截图断言 | 已验证 [V1 GPU本地, 2026-12-16, ad1411d] | `--ignored` 两测试通过（2 passed，含中心均值/蓝簇主色断言）；日志 `docs/evidence/logs/gpu-headless-2026-12-16.log`（macOS arm64，Apple M5 Pro）；托管 CI 无 GPU，不作 V0 证据 |
| Capability 注册 | 第一阶段代码已落（2026-12-16 `cargo check/test --workspace` 全过，见附注） | `pure caps` 输出为准；契约测试校验示例对 Schema、组完整性与重名 |
| Lua 宿主 | 已验证 [V0 非GPU CI] | `cargo test -p pureengine_lua` 通过（含隔离/沙箱/超时/内存上限） |
| JS/TS 宿主 | 已验证 [V0 非GPU CI] | `cargo test -p pureengine_js` 通过（含类型剥离/模块/错误折叠/沙箱/超时） |
| CLI `pure` | 已验证 [V0 非GPU CI] | `cargo test -p pureengine_cli` 通过；子命令 caps/describe/schema/guide/init/check/run/sim/call/eval/test/types/mcp（另含独立 `pure-simulator`） |
| MCP | 已验证 [V0 非GPU CI] | stdio JSON-RPC `initialize`/`tools`/`resources`/`prompts`、`check`/`run`/`reset` 控制面专工具、`screenshot` `inline_image` 块及未知方法 `-32601` 均已验证；默认持久会话（保留 `--oneshot` 与兼容 `--session`） |
| 示例与模板 | 已验证 [V0 非GPU CI] | 六示例与六新建项目 `pure check`+`pure test` 通过；两套 TS 示例 `tsc --strict` 通过 |
| CI | 已验证 [V0 非GPU CI] | `.github/workflows/ci.yml` 三平台矩阵。最近一次托管运行 49767038437（`82f4ed3`，2026-12-16）：`ubuntu-latest`（1h12m24s）、`macos-latest`（34m45s）、`windows-latest`（1h29m56s）的 `check-test` 作业全部通过（覆盖 fmt/check/clippy/unit+frame_loop/六示例 check+test） |
| 大规模 A/B 实验子系统（ADR-0008） | 部分实现 [V0 非GPU] | 2026-12-24：`pure_spec`（`experiment`/`flow_graph`）、`pureengine`（`experiments`/`experiment.*` 7 项能力、`ScopeOwned`、`engine.flow.stage`）、`pureengine_js`（`oxc_ast` 抽取）、`pureengine_cli`（`pure exp` 子命令族、`syn` Rust 抽取、Lua 词法扫描、离线 HTML 浏览器、MCP `exp_flow_*`、`experiments.d.ts`）及 `examples/ab_lab_2d_mixed` 已落；`cargo fmt --check`、`clippy -D warnings` 及 `pure_spec`/`pureengine`/`pureengine_lua`/`pureengine_js`/`pureengine_cli` 全过（fixtures 已刷新）。限制：Lua 为词法扫描、CAS 仅 `file://`/本地、未接云 `s3://` 与 Tier 1 AST 自动重写 |
| 游戏数据管理、现场恢复与确定性回放（ADR-0009） | 已验证 [V0 非GPU] | 2026-12-25：`pure_spec`（`replay` 契约/PRNG/规范哈希/字段 Diff）、`pureengine`（`data_store`/`state_manager`/`replay` + `data.*`(8)/`state.*`(5)/`replay.*`(8) + `PureEntityKey` + 无损浮点反射 + 全局 UI 观察者 + `RuntimeAssets` 配方重建 + 内存 `CheckpointRing` 与 Flight Recorder + 7 阶段管线接入）、`pureengine_lua`/`pureengine_js`（`engine.on_snapshot` / `restore` 钩子）、`pureengine_cli`（`pure replay {inspect,run,diff,restore,pack,unpack}`、`pure test --record-on-fail/--replay/--from-checkpoint`、MCP `replay_inspect`/`replay_diff`、刷新 4 份 fixtures）。验证：`cargo fmt --check`、`cargo check --workspace --all-targets`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 及 7 示例 `pure check`/`pure test` 全过；未跑项：GPU V1 `--ignored` 截图测试（Linux VM 无 GPU） |
| Agent 友好度 Sprint 1（M7 切片一） | 已验证 [V0 非GPU] | 2026-12-25（`0b74a8c`）：主题化 `system.guide`（8 主题，`GUIDE` `< 4 KiB`）、`system.capabilities` `preset` 过滤、分层 `llms.txt`、`render.viewport_summary`/`project`/`unproject`、`world.observe` `keys` 绑定与 `world.look_at`、`app.screenshot` `annotate` 叠绘与 `app.screenshot_diff`、MCP `check`/`run`/`reset`/`resources`/`prompts`/`inline_image`/`-32601` 全部落地。未跑项：GPU V1 `--ignored` 截图测试 |
| Agent 友好度 Sprint 2（ADR-0010） | 已验证 [V0 非GPU] | 2026-12-25（`dab17b7`）：`verify` 引擎与 `verify.{add,remove,list,check,configure}`（`list`/`check` 旁路、自动 `replay.dump_incident`）、`app.step_until`（单 Pending 复用、`max_frames` + `event`/`data`/`entity`/`error`/`invariant_violation`）、CLI `pure fuzz`（确定性 PRNG + 停滞死锁检测 + 自动事故导出）与 `pure replay shrink`（Delta Debugging 输入分块裁剪 + 尾部帧二分），`pure caps --json` 当时为 124 项。验证：`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`verify_flow`（1）、`replay_cli`（3，含 `fuzz → shrink` 端到端）、`pureengine --lib`（72）、`cli`（29）全过 |
| Agent 友好度 Sprint 3（ADR-0011） | 已验证 [V0 非GPU] | 2026-12-25（`e6f41e5`）：`asset.create_pixel_art` / `asset.create_sfx`（`AssetRecipe::PixelArt`/`Sfx` 检查点重建、`audio.play` 支持 `runtime:sfx/*` 并保持 `requires("audio")`）、`asset.create_mesh`（`custom`/`heightmap`）、`spatial.*`（6 项只读查询与 A* 寻路）、`gameplay.rs`（6 个声明式组件于 Phase 4 确定性推进）、`ui.panel`/`ui.progress_bar`/`ui.set_text`（`label`/`button` 可选 `parent`）、`input.state` 边沿字段；刷新 4 份 fixtures（`pure caps --json` 共 135 项，`llms.txt` 16,100 B）。验证：`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`gameplay_flow`（3）、`pureengine --lib`（73）、`cli`（29，含 `tsc --strict` 与 `llms.txt` 预算门禁）全过；未跑项：GPU V1 `--ignored` 截图测试 |
| Agent 友好度 Sprint 4（ADR-0012） | 已验证 [V0 非GPU] | 2026-12-25：`attach.rs`（Unix 域套接字 `0600` + 随机令牌文件鉴权、内部 ID 重写、`pure sim --control-socket`、`pure call/mcp --attach`）、模拟器 `F10`（检查点书签）/ `F11`（黑匣子导出）快捷键、`PureExtension` Rust Trait（`Hosts::extensions`）、`project.toml` 可选 `engine_version` / `schema_version` 兼容性警告、`mcp::serve` 暂停空闲阻塞唤醒优化、以及 [web-wasm-spike.md](web-wasm-spike.md)（仅调研未实测）。全量验证：`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全过（`pure_spec` 26、`pureengine --lib` 74、`extension_sdk` 1、`frame_loop` 9+2 ignored、`gameplay_flow` 3、`replay_flow` 4、`verify_flow` 1、`pureengine_cli` 4+1(`attach_cli`)+29+2+3、`pureengine_js` 1+16、`pureengine_lua` 8，共 182 passed）；未跑项：GPU V1 `--ignored` 截图测试、桌面窗口/Windows V2 与 WASM 浏览器实测 |
| 多类型游戏压测缺陷修补（分支 `fix/multi-genre-engine-patches`） | 已验证 [V0 非GPU] | 2026-12-25：经 6 类游戏（2D ARPG `dungeon-and-blade`、3D 开放世界 `skyseal-echoes`、2D RTS `starfront-rts`、2D MOBA `aether-arena-moba`、3D 塔防 `bastion-3d-td`、Lua 5.4 卡牌肉鸽 `spire-chronicles-lua`）压测并修补 10 项缺陷：`serde_json` 启用 `float_roundtrip`（E-10，`data.save/load` 与 `replay` SHA-256）、`canonicalize_json` 规范化 `[-2^53, 2^53]` 整数浮点（E-11）、`canonical_entities_view` 结构签名稳定排序（E-09）、Lua `install_group_proxies` 调用 `strip_markers` 且 `engine.array({})`/`engine.object({})` 强制空容器类型（E-17/E-17b）、`render.viewport_summary` `no_render` 递归父级/Flex 回退（E-06）与 `Mesh3d` 真实 `MeshAabb::get_aabb`（E-12）、`spatial.*` 垂直胶囊体精确射线与线段距离（E-13）、`collect_modules` 项目相对路径键 + `PureResolver` `base` 相对解析与 `.ts/.mts/.cts` 缺省扩展名转译 + Lua 调用方相对 `require`（E-01/E-02）。验证：`pure_spec`（27）、`pureengine --lib`（75）、`gameplay_flow`（6）、`replay_flow`（4）、`verify_flow`（1）、`frame_loop`（9+2 ignored）、`pureengine_js`（1+17）、`pureengine_lua`（9）及 6 类游戏 `pure check`/`pure test`/零 `ui_issues`/9-域 `state.restore`/回放 `inspect`+`run` 全过；未跑项：GPU V1 `--ignored`、Windows V2 |
| 多类型游戏压测第二波增强（分支 `fix/multi-genre-engine-patches`） | 已验证 [V0 非GPU] | 2026-12-26：完成剩余增强并刷新 4 份 fixtures（`pure caps --json` 138 项，`llms.txt` 16,447 B）：`asset.create_pixel_art`/`asset.create_sfx`/`data.*`/`spatial.*` 补齐强类型返回 Schema（E-03）；`PendingInputEdges` 在 `phase4_update` 结束处推进，确保跨脚本同帧输入边沿次帧及暂停期 RPC 可见（E-07）；`LOG_PLUGIN_INSTALLED` + `tracing::dispatcher::has_been_set()` 守卫消除同进程多引擎 `bevy_log` 报错（E-08）；`3d` 指南补充 `heightmap` 与 `engine.control` 权限提示（E-14）；新增 `PureHeightmap3d`（含 `Vec<f32>`/`Vec<Vec<f32>>` `ReflectDefault`）、`PureBody3d`（固定重力与地形着地）、`spatial.sample_height`、`spatial.find_path_3d`、`raycast_3d` 地形步进及 `ui.set_progress`（E-15）。注：E-16（`profile.dev.package."*"` 维持 `opt-level = 3`）为保留 Bevy 运行时性能与构建缓存有意不降级。验证：`cargo fmt --check`、`clippy -p pure_spec -p pureengine -p pureengine_js -p pureengine_lua -p pureengine_cli --lib --bins -- -D warnings`、`pureengine --lib`（75）、`gameplay_flow`（7）、`pureengine_cli --test cli`（29，含 `tsc --strict` 与 `llms.txt` 预算）、6 类游戏 `pure check`/`pure test` 与 `skyseal-echoes` 日志报错清零、`dungeon-and-blade` `fuzz --steps 60 --seed 42 --check-ui` 全过；未跑项：GPU V1 `--ignored`、Windows V2（`pure_spec`/`pureengine_js`/`pureengine_lua` 本波未改源码，沿用第一波证据） |

> 上表各行的 `[V0 非GPU CI]` 指「非 GPU 自动化测试，可在托管 CI 复现」，已由运行 49767038437（`82f4ed3`）三平台全绿记录支撑（见 CI 行）。

本机总验证（2026-12-16）：`cargo fmt --check`、`cargo check --offline --workspace --all-targets`、`cargo clippy --offline --workspace --all-targets -- -D warnings`、`cargo test --offline --workspace` 通过（非 GPU 全过；2 项 GPU 截图测试默认忽略，G-01 已关闭为 V1 证据）。第二轮架构自省当日重跑两项 GPU 测试通过，日志入 `docs/evidence/logs/gpu-headless-2026-12-16.log`（绑定 `ad1411d`，`82f4ed3` 待 GPU 机补跑）。

已新增 `collision.overlap_2d`、`ui.label`、`ui.button`、`ui.click`（M6a）。其 Phase 5 `GlobalTransform` 消费语义为 `[目标态→followup 第二阶段]`，当前基线使用 `TransformHelper::compute_global_transform`。

## 已知差距与未验证项

| 编号 | 项 | 状态 |
|---|---|---|
| G-01 | GPU headless 截图像素断言 | 已关闭为 V1 证据（2026-12-16 本地 GPU 机通过，日志 `docs/evidence/logs/gpu-headless-2026-12-16.log`，对应 `ad1411d`）；残余：`82f4ed3` 尚未在 GPU 机重跑、托管 CI 无 GPU（见 testing V1 定义）、逐像素金图未做、容差按实测标定（可能跨驱动漂移） |
| G-02 | Windows 运行时行为 | 托管运行 49767038437 的 `windows-latest` `check-test` 作业已通过（`82f4ed3`，耗时 1h29m56s）；每次推送后需重新验证，仍未作桌面实机 V2 宣告 |
| G-03 | 脚本内存上限、热重载专项测试 | 已关闭（2026-12-15）：正反例 + 变异验证（禁用 `set_memory_limit` 后真实 FAIL），证据入 `docs/evidence/logs/` |
| G-04 | `pure types` 非 featured / 脚本组件字段精度 | 大部关闭（2026-12-15）：字段级生成 + tsc 正反例；残余：脚本组件索引签名回退、深度第 3 层 `unknown`——关闭条件与计数统一登记于本表，见 `docs/evidence/2026-12-15-audit.md` |
| G-05 | 截图像素金图比对 | 能力已落 [V0 非GPU]：`app.screenshot_diff`（容差/`ignore_rects`/MAE/RMSE/热力图）已实现并单测；GPU 真实渲染帧金图回归仍待 V1 GPU 机验证 |
| G-06 | M6 扩展 | M6a（collision/ui 便捷能力）已落，语义待管线对齐；M6b（物理/WebSocket/打包导出）未立项，须经 [roadmap.md](roadmap.md) 扩展准入后启动 |
| G-07 | 真实窗口键鼠点击自动化 | 未验证：按键注入/按钮激活已在无渲染测试验证，窗口路径不在 V0/V1 证据内 |

## 后续顺序

1. 按 [architecture-review-followup.md](architecture-review-followup.md) 的第零阶段与四阶段对齐（每阶段须带本表证据档位回填）；
2. 每次 Bevy 升级后重跑 V1 GPU 两测试并保存日志入 `docs/evidence/logs/`；
3. M6b 另行立项评审，不预先扩范围。

在下一里程碑评审前，不应以「先让它编译」为由改变 Capability 公开形状；公开契约变更须走 [evolution.md](evolution.md) 分级。

---

## 附录：历史快照（已取代，不作当前依据）

2026-12-15 盘点（能力 76、Lua 4/JS 7、审计机无 GPU 等）已由本页现行表取代；原始证据见 `docs/evidence/2026-12-15-audit.md` 与 git 历史。D-01…D-10 关闭台账见 [technical/implementation-plan.md](technical/implementation-plan.md) §4（归档附录）。

> 2026-12-16 第一阶段代码对齐（权限矩阵/ControlPlaneOnly/path_guard/[limits]/asset.release/INTERNAL_COMPONENTS/List-Set整体替换/$asset禁止输出/requires集中门禁/scene空实体保留/restore实体重映射/world.remove原子预检）已写入工作区，已由 `cargo check --workspace --all-targets` 与 `cargo test --workspace` 验证（非 GPU 全过，2 项 GPU 忽略）。`world.spawn/set/remove/reparent` 按 ADR-0007 R3 过渡暂免标签、不判归属。

> 2026-12-16 第二/三阶段子集：collision 改用 TransformHelper/GlobalTransform；Session 新增 session_id/sim_step/world_rev（time.info/app.stats/ScreenshotInfo 输出）；rpc 控制旁路仅 operation.*（op_id 精确匹配）+ Pending 等待遥测（app.stats）；MCP 默认持久（--oneshot/--session 兼容）；Lua engine.array/object 标记剥离；RuntimeAssets by_id 强类型 AssetKey；world.batch（顺序应用、首失败停并附 ops[i] 路径——跨 op 零副作用预检未完全实现，见 capability-spec）与 world.observe（expected_*_rev 校验）已注册。七阶段管线替换、依赖级热重载、operation 双前端 accepted 契约仍为目标态。

> 2026-12-16 续：accepted 信封与 `op_id`（`op-<session_id>-<seq>`）已实现，`operation_completed` 仅脚本来源触发（RPC 保持行序 1:1）；`unload` 钩子、`ScriptOwned` 归属标记与清理、`clean_on_reload` 已落地；`world.batch` Phase A 增加值级预检：spawn/set/remove（resolvable）的组件构建与必需关系检查；`runtime_assets` 记录 owner。（注：原记录曾称“`script_update` 后接 `TransformSystems::Propagate` 传播”，2026-12-24 核查 `crates/` 内 0 命中，`engine.rs` 尚未接线，仍待 followup 第二阶段。）
> 已知差距：七阶段管线、`result` 内嵌信封、`asset_loaded`/`scene_spawned` 细分事件、alerts typo、热重载依赖模块追踪、回调隔离类型级隔离、`TransformSystems::Propagate` 接线、`82f4ed3` V1 GPU 重跑证据。

> 2026-12-16 续（第三阶段依赖追踪）：`script::collect_modules` 静态扫描相对/裸名 `require`/`import` 并在项目根内读取（Lua 缺扩展名补 `.lua`），`ScriptHub.loaded_modules` 存快照，`reload_changed` 同时比对入口与依赖；Lua 注入受限 `require`（`pureengine` + 已收集模块），JS 把模块填入 loader `sources`（`.ts` 依赖先转译）；`ui.label`/`ui.button` 自建实体也打 `ScriptOwned`。已知限制：依赖扫描仅一层、`script.eval` 无模块快照、宿主 `watched_files` 未加入 trait（Hub 侧实现）。

> 2026-12-24 方案 A 收口（`dc30020`，局部缺陷修复 + 文档对齐）：`scene.rs` `remap_entities` 改为基于反射 `TypeInfo`（结构体/元组/列表/数组/集合/Map/Option/Enum）精准重写 `Entity` 引用；`reflect_json.rs` `new_inline_value` 为 `Entity` 提供 `Entity::PLACEHOLDER` 初值以支持 `Option<Entity>`/`Vec<Entity>`；`script.rs` `reload_changed` 改为重载前快照 `ScriptOwned` 实体与 `RuntimeAssets` ID，仅在 `load` 成功后回收旧归属。验证：`cargo fmt --check`、`cargo clippy -p pureengine --all-targets -- -D warnings`、`cargo test -p pure_spec`、`cargo test -p pureengine --lib`、`cargo test -p pureengine --test frame_loop` 全过。

> 2026-12-24 方案 B 对齐（工作区待提交）：四项 ADR/设计复议已决议（`ADR-0007` R1 保持免标签与回收专用 `ScriptOwned`、`ADR-0005` R1 V0 规范 ECS 快照确定性、`scripting.md` §8 保持事件回调、§10 失败按 `ScriptOwned` 增量回滚）。已落地：`pure_spec` `CapabilitySpec` 新增 `execution`/`accepted`/`behavior`（标注 `app.step`/`app.screenshot`/`asset.load`/`scene.spawn` 并刷新 `pure types` fixture）；`engine.rs`/`events.rs`/`rpc.rs`/`operation.rs`/`app.rs` 接入七阶段管线（Phase 3 同帧输入事件与 `SubscribedEvents` 按需 Tap、Phase 4 `SimulationSet`、Phase 6 `TransformSystems::Propagate` 后递增 `world_rev` 与三计数 `Pending::Step` 结算及热重载轮询）、扩展 Phase 1 只读旁路（含 `call` 包装，并修复 `rpc::serve` 误吞已有 Pending 期间旁路响应的 Bug）、补齐 `asset_loaded`/`asset_load_failed`/`scene_spawned` 与跨会话迟到截图过滤；`bridge.rs`/`ctx.rs` 发布无 `ScriptHub` 指针的 `ScriptView`、RAII `VmBusyGuard`/`OriginGuard`、panic `world_tainted`（透出 `app.info`）；`script.rs`/`pureengine_lua`/`pureengine_js` 增加 `ScriptHost::watched_files`、`collect_modules` 递归防环扫描、A4 失败热重载增量回滚与 JS `emit_to` `ctx.drain_jobs()`。验证：`cargo fmt --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`pure_spec`（12）、`pureengine --lib`（55）、`frame_loop`（9，2 GPU 忽略）、`pureengine_lua`（7）、`pureengine_js`（15）、`pureengine_cli`（23）及六示例 `pure check`/`pure test` 全过。残余：待推送触发托管 CI、GPU 机重跑 V1、`ResolvedValue` 中间层、`Session` 子结构体拆分、G-04/G-05/G-07 与 M6b。

> 2026-12-25 Cocos 式本地自编译模拟器（工作区待提交）：新增 `crates/pureengine/src/simulator.rs`（`EngineOwned` HUD/错误横幅叠加层、`F3`/`F5`/`Shift+F5`/`F6`/`F7`/`F8`/`F9`/`F12` 快捷键、`project.toml` 变更检测与 Relaunch 标志、重载后清理过期错误）、`crates/pureengine_cli/src/{sim_runner.rs,simulator_main.rs}`（`pure sim` 与独立 `pure-simulator` 共享启动器，窗口模式 Relaunch 走 `exec`/重拉起自身规避 winit 单进程单 `EventLoop` 限制）、`scripts/build-simulator.{sh,ps1}`（引擎层 SHA256 指纹跳过缓存，host triple 复用 `target/{debug,release}` 缓存，支持 macOS `--bundle-app` 与可选 `--dynamic-linking`），并同步 `.gitignore`（`/dist/`）、`README.md`、`docs/cli-and-mcp.md`、`AGENTS.md` 与 `pure init` 模板提示。验证：`cargo fmt --check`、`cargo check --workspace --all-targets`、`cargo clippy --workspace --all-targets -- -D warnings`、`pure_spec`（12）、`pureengine --lib`（61，含 6 项模拟器单测）、`frame_loop`（9，2 GPU 忽略）、`pureengine_cli`（27，含 4 项模拟器集成测）全过；`api.json`/`pureengine.d.ts`/`pureengine.lua`/`llms.txt` 逐字节无变化；`scripts/build-simulator.sh --dev` 首次 3.84s、二次跳过 0.735s、向 `examples/` 新增临时 `.ts` 后仍跳过（0.376s），独立 `dist/simulator/x86_64-unknown-linux-gnu/pure-simulator` 在 `/tmp` 目录运行 `examples/hello_2d_ts` 通过。未跑项：`--release` 模拟器编译、Windows `.ps1`、macOS `--bundle-app`、带 GPU 桌面窗口快捷键/热重载实机验收（VM 无 GPU）；`--control-socket` 未纳入本轮。
