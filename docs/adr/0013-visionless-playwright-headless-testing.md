# ADR-0013：面向无视觉模型与零 GPU 无头环境（Playwright 式）的开发测试体系

- **状态**：已采纳（2026-12-26，L2 演进，覆盖 Phase 1–5）
- **决策范围**：`pure_spec`（规范哈希/匿名实体排序）、`pureengine`（`headless` 子模块：CPU Taffy UI 布局、`PureSemantic` 与 Game ARIA 语义树、视觉可读性 CPU 审计、ASCII 空间画布与语义帧差、CPU 命中与可交互性门禁、虚拟音频后端、事件历史、`NoRender` 资产元数据与双档软渲染）、`pureengine_js`（规范模块解析与 Spec Runner VM）、`pureengine_cli`（Playwright 式 `pure test` 外部驱动器、Failure Trace Dossier、MCP 盲测捷径工具）
- **关联**：[ADR-0002](0002-single-capability-registry.md)、[ADR-0005](0005-agent-verification.md)、[ADR-0009](0009-game-data-management-and-deterministic-replay.md)、[ADR-0010](0010-verification-invariants-and-fuzz-shrinking.md)、[ADR-0011](0011-procedural-assets-spatial-and-gameplay-primitives.md)

## 背景

在两款原生大型实战游戏（2D 横版动作《深渊之刃》与 3D 开放世界《天印：苍穹回响》）的零 GPU 无头压测后，PureEngine 暴露出距离「无视觉能力（纯文本）AI 模型也能开发并端到端测试游戏，且在无 GPU 环境具备 Playwright 级体验」仍有六类结构性缺口：

1. **地基确定性与精度缺陷（`E-01`..`E-13`）**：`serde_json` 缺 `float_roundtrip` 阻断 `replay inspect`/`data.save` 自校验；`no_render` 缺 UI 布局求解导致复合 UI 100% 假阳性；`state.restore` 匿名实体置换破坏 ECS 哈希；`Mesh3d` 包围盒硬编码 `0.5`；胶囊体射线退化为球体；脚本模块解析与 Phase 4 边沿输入丢失。
2. **无视觉语义“眼睛”缺失**：`viewport_summary` 仅为扁平列表，未尊重 `Visibility::Hidden`/`Display::None`/Z 序遮挡，缺乏视觉可读性审计（WCAG 对比度、文字溢出、无光照、2D Z 冲突）、零 GPU ASCII 空间画布与动作前后语义帧差（Action Delta）。
3. **无头交互与可交互性（Actionability）脱节**：`ui.click` 仅凭实体 ID 盲触 `Activate`，对隐藏/越界/被弹窗遮挡的按钮仍判成功（假绿）；鼠标坐标注入在 `no_render` 不触发 UI/世界命中（`G-07`）。
4. **测试框架缺失外部控制流**：`pure test` 仅支持世界内脚本按固定帧数盲跑，迫使游戏在 `update` 手写 `frame === N` 状态机或外挂 Python RPC 脚本，缺乏 `test()`/`expect()`、自动等待（Auto-Wait）与失败动作级 Trace 简报。
5. **`NoRender` 全感官一致性缺口**：音频能力在 `no_render` 被硬拦截；缺事件环形缓冲与自定义玩法事件；缺动态多分辨率视口切换与磁盘资产元数据读取。
6. **零 GPU 软渲染双档缺失**：无纯 CPU 示意 PNG（零驱动）与可选 `--software` `wgpu` 软件适配器切换。

## 决策

1. **零新增第三方重依赖原则**：
   - 启用 `serde_json` 的 `float_roundtrip` 特性修复 `E-10`；
   - 复用 `Cargo.lock` 中与 `bevy_ui` 精确同版本的 `taffy = "0.14.0"` 在 `Mode::NoRender` 的 Phase 5 运行纯 CPU UI 布局求解，写入 `CpuUiLayoutCache`，根治 `E-06` 并让无头布局、遮挡与点击坐标与有 GPU 环境同源。
2. **统一 `headless` 子系统与 `PureSemantic` 反射组件**：
   - 在 `crates/pureengine/src/headless/` 下收敛 CPU 布局、Game ARIA 语义树、视觉可读性 CPU 审计、ASCII 空间画布、语义帧差与虚拟音频后端；
   - 新增反射组件 `PureSemantic { role, label, state, tags, disabled, description }`，纳入 `TypeIndex` 与 `CheckpointV1`；
   - 新增只读旁路能力 `render.semantic_snapshot`、`render.text_view`、`render.semantic_diff`、`render.set_viewport`；并将视觉审计接入 `verify.*`（`visual_lint` / `ui_no_text_overflow` / `ui_min_contrast`）。
3. **Playwright 定位器、CPU 命中与严格可交互性门禁**：
   - 新增 `interact.{locate, hit_test, click, hover, drag}` 与复合输入 `input.{tap, type_text, sequence}`；
   - `ui.click` 新增可选 `locator` 与 `force` 字段，默认执行严格可交互性校验（可见、未隐藏、在视口内、未禁用、中心点 CPU 逆 Z 序命中未被遮挡），不满足时返回结构化 `INVALID_STATE` 错误并附 `reason` 与 `occluded_by` 详情（`force: true` 保留显式逃生口）。
4. **`NoRender` 虚拟音频、事件历史与增强 `step_until`**：
   - `Mode::NoRender` 启用 `VirtualAudioState` 跟踪所有 `audio.play/pause/resume/stop/set_volume/list/history` 生命周期（按 `fixed_dt` 推进并发出 `audio_started`/`audio_finished`）；
   - 新增 `event.emit` 与 `event.recent`（最近 256 条带 `sim_step`/`frame` 的事件环）；
   - 扩展 `app.step_until` 支持事件 `payload_match`、组件点路径、`ui` 定位器状态条件与 `audio` 播放条件。
5. **Playwright 式外部驱动 `pure test` Spec Runner 与 MCP 盲测组合工具**：
   - `pure test` 保留既有世界内 `tests/*.ts`/`*.lua` 向后兼容，同时识别 `tests/*.spec.ts`/`*.spec.js`（在独立 QuickJS 控制侧 VM 中运行，零 Node 依赖，提供 `test`/`describe`/`expect`/自动等待/`beforeEach` checkpoint 秒级重置，失败自动写出 `.pure/traces/<case>.trace.json` Failure Trace Dossier）；
   - `pure mcp` 新增高层低 Token 工具 `snapshot`、`act`、`assert`，并保持所有底层能力仍走单一注册表（遵守 ADR-0002）。
6. **零 GPU 软渲染双档**：
   - Tier A：`app.screenshot({ mode: "schematic" })` 纯 Rust CPU 绘制实体/碰撞体/UI/标签示意 PNG（在 `no_render` 直接可用，零 GPU 驱动依赖）；
   - Tier B：`pure run --headless --software` 设置 `WgpuSettings { force_fallback_adapter: true, .. }`，供带 Mesa Lavapipe / Windows WARP 的无硬件 GPU CI 执行真着色器与 `app.screenshot_diff` 回归。

## 取舍与后果

- **收益**：纯文本模型无需任何图像视觉能力即可完成“建场景 → 查语义树/ASCII 画布/视觉审计 → 按角色/文案真实点击交互 → 断言音效/事件/状态 → 失败读 Trace Dossier 并自动回放裁剪”的完整闭环；所有测试默认毫秒级零 GPU 运行。
- **代价**：`ui.click` 默认严格可交互性校验会令以往依赖点击隐藏/越界按钮的旧测试显露真实问题（符合反假绿原则，必要时可显式传 `force: true`）；`CpuUiLayoutCache` 的文本尺寸基于字符宽度系数估算（ASCII 0.56em / CJK 1.0em），与真实字体光栅化存在小幅容差，不替代 V1 实机字体像素精校。
