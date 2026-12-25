# ADR-0011: 程序化资产、空间查询与声明式玩法原语

- **状态**：已采纳（2026-12-25，M7 Sprint 3）
- **决策范围**：`pure_spec::replay::AssetRecipe`、`caps/asset.rs`、`caps/audio.rs`、`gameplay.rs`、`caps/spatial.rs`、`caps/ui.rs`、`caps/input.rs`
- **关联**：[ADR-0009](0009-game-data-management-and-deterministic-replay.md)、[ADR-0010](0010-verification-invariants-and-fuzz-shrinking.md)

## 背景

Agent 在没有外部美术/音频工具链的情况下制作可玩原型时，需要：

1. 直接通过结构化 JSON 合成像素画、图案纹理、复古 SFX 音效和自定义/高度图网格，并且这些运行时资产必须能随检查点无损恢复；
2. 零外部物理/寻路依赖的确定性 2D/3D 空间查询（射线、重叠、最近邻、A* 网格寻路）和可检查点化的声明式玩法组件；
3. 最小完整的 UI 布局/进度条/文本更新能力与边沿触发输入观测。

## 决策

1. **程序化资产与 `AssetRecipe` 恢复**：
   - 在 `pure_spec::replay::AssetRecipe` 中新增 `PixelArt` 和 `Sfx` 两个变体；`state_manager` 按 `Texture/PixelArt -> Mesh/Sfx -> Material2d/Material3d` 依赖顺序重建。
   - 新增 `asset.create_pixel_art`（支持 ASCII `palette`+`rows`+`scale` 以及 `checker`/`gradient`/`noise`/`rounded_panel` 图案）、`asset.create_sfx`（纯 Rust 16-bit mono PCM WAV 合成器，预设 `jump`/`coin`/`hit`/`explosion`/`select`/`powerup`）、以及 `asset.create_mesh` 的 `"custom"` / `"heightmap"` 形状。
   - `audio.play` 接受 `runtime:sfx/<n>` 键并校验 `TypeId::of::<AudioSource>()`，`NoRender` 模式显式注册 `Assets<AudioSource>` / `Handle<AudioSource>`。
2. **声明式玩法组件（`gameplay.rs`）**：
   - 新增 `PureCollider3d`、`PureTilemap2d`、`PureBody2d`、`PureTween`、`PureTimer`、`PureSpriteAnim`，全部派生 `#[reflect(Component, Default, Clone)]` 并注册进 `register_world_components` / `register_types`。
   - 由 Phase 4 在非暂停帧调用 `gameplay::tick_gameplay(ctx, dt as f32)` 确定性推进：轴分离瓦片碰撞、`tween_completed`/`timer_fired` 事件写入 `EventQueue`、帧动画推进。
3. **空间查询（`caps/spatial.rs`）**：
   - 新增 `spatial.raycast_2d`、`spatial.raycast_3d`、`spatial.overlap_circle`、`spatial.overlap_sphere`、`spatial.nearest`、`spatial.find_path_2d`（确定性 A*），全部为只读能力（`Danger::ReadOnly`）。
4. **UI 与输入边沿状态**：
   - 新增 `ui.panel`、`ui.progress_bar`、`ui.set_text`，并为 `ui.label`/`ui.button` 添加可选 `parent` 以支持 Flex 子布局（向后兼容）。
   - `input.state` 新增 `just_pressed_keys`、`just_released_keys`、`just_pressed_mouse`、`just_released_mouse`。

## 取舍与后果

- 零新增 C/WASM/重型物理依赖，所有原语在 `--no-render` 下确定性可测且与检查点/回放天然兼容。
- `PureBody2d` 为轻量运动学 + 瓦片碰撞，不替代专业刚体物理引擎（复杂刚体仍留给后续扩展 SDK 或专用插件）。
- `llms.txt` 体积随新增能力增长，须通过 `pure types` 刷新夹具并维持紧凑分层门禁。
