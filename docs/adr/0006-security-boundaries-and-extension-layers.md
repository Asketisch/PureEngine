# ADR-0006：安全权限边界、资源配额与 M6 能力三层扩展宪章

- 状态：已接受（设计定稿；§2-3 安全边界/配额第一阶段代码已落地并验证，见 status.md）
- 日期：2026-12-16
- 关联：[ADR-0002](0002-single-capability-registry.md)、[ADR-0003](0003-reflection-json-and-script-components.md)、[ADR-0005](0005-agent-verification.md)；T-18、T-20、T-22、T-36、T-37

## 背景

2026-12-16 架构自省发现安全边界与能力扩展层面存在三类系统性隐患：

1. **权限与互锁矛盾**：`script` 权限标签与 `vm_busy` 互锁导致其永远不可达；同时大量全局影响能力（`time.*`、`app.set_window`、`world.clear`、`world.set_resource`、`input.*`）完全免检，而 `fs.read` 成为零使用的僵尸标签；
2. **沙箱提权与引擎侧耗尽**：`fs.write`（`scene.save`/`app.screenshot`）允许相对项目根写入，可能覆盖 `project.toml` 或 `scripts/*.lua` 借热重载执行任意代码；且脚本在单次回调内循环创建 4096×4096 纹理或大量实体可穿透 VM `memory_mb` 限制；
3. **M6 扩展分层失焦**：`PureCollider2d` 与 `ui.*` 引入了两套与核心“通用反射 ECS”相冲突的约定（且 `PureCollider2d` 与“隐藏 `pureengine::` 命名空间组件”规则冲突）。

## 决策（已接受）

### 1. 消除死权限与重构权限矩阵

- **控制面独占的脚本管理（移除死标签 `script`）**：`script.load`、`script.unload`、`script.reload`、`script.eval`、`script.clear_errors` 严格限定为 `Origin::Host | Rpc | Cli` 控制面能力，脚本来源调用一律拒绝（不再保留永远无法触发的 `script` 权限标签）。只读查询 `script.list` 与 `script.events` 维持开放；
- **重划 6 类有效脚本权限标签（最小授权）**：

> 下表是本 ADR 定稿时的矩阵。逐能力的现行目标矩阵以 [ADR-0007](0007-trust-boundaries-and-script-authorization.md) §4 为唯一推导源；下表标注「ADR-0007 修订」的行以 ADR-0007 为准。

| 标签 | 覆盖能力 | 说明 |
|---|---|---|
| `fs.read` | `asset.files`、文件类 `asset.inspect` | 枚举项目文件系统树与元数据。**ADR-0007 修订**：`asset.load`、`scene.spawn` 也须 `fs.read` |
| `fs.write` | `app.screenshot`、`scene.save` | 仅允许写入受控输出域（见第 2 节） |
| `engine.control` | `app.pause/resume/step/quit/set_window`、`time.set_scale/set_max_delta/set_fixed_delta`、`render.set_msaa/set_clear_color/set_ambient` | 改变引擎主循环、窗口、全局时间或渲染配置。**ADR-0007 修订**：另含 `log.clear` |
| `world.admin` | `world.clear`、`world.set_resource`、`scene.restore` | 跨脚本全局破坏性清理、直接覆写全局资源或批量场景覆盖。**ADR-0007 修订**：另含 `world.despawn` |
| `input.inject` | `input.key/mouse_move/mouse_button/mouse_wheel/release_all`、`ui.click` | 合成输入注入与模拟 UI 激活（`input.state`/`input.key_codes` 维持只读开放） |
| `audio.write` | （ADR-0007 新增）`audio.play/stop/pause/resume/set_volume` | 音频播放控制 |
| `net` / `process` | 预留给 M6+ 网络与子进程能力 | v1 尚无实现能力 |

> 注：内置示例与 `pure init` 模板按实际所需在 `project.toml` 显式声明最小 grants。**ADR-0007 修订**：默认授权（`grants = []`）的脚本可以使用免标签的只读能力、`world.spawn/set/get/query`、`asset.create_*`、`ui.label/button` 与 `collision.overlap_2d`；`asset.load`、`scene.spawn`、`audio.*` 写操作与 `world.despawn` 需要对应标签。

### 2. 统一路径域安全与防提权隔离

- 所有文件路径校验收敛到引擎核心单一路径安全服务（`path_guard`），按**路径域**强制隔离：
  - **脚本域**：只读，相对项目根下的 `scripts/` 与 `tests/`（遵循受控模块解析）；
  - **资产域**：只读，相对项目 `<root>/assets/`；
  - **输出域（`fs.write` 唯一可写范围）**：仅允许写入 `<root>/.pure/screenshots/`、`<root>/.pure/saves/`（Step3 冻结为固定两域，不再提供可配置的输出子目录，见 [project-format.md](../project-format.md) §4.1）；
- **硬保护黑名单**：无论是否授予 `fs.write` 或 `"*"`，任何 Capability 的写文件操作一律硬拒绝覆写 `project.toml`、`AGENTS.md`、`scripts/`、`tests/`、`assets/`，彻底切断 `fs.write → 热重载` 提权链；
- 统一在 `canonicalize` 后验证前缀包含关系，拒绝绝对路径、`..` 与逃逸出域的符号链接。

### 3. 引擎侧会话资源配额与运行时资产回收

- 在 `project.toml` 增设 `[limits]` 会话级引擎资源预算（带合理默认值，拒绝非法/负值）：
  - `max_entities`（默认 10,000）
  - `max_runtime_assets`（默认 1,024）
  - `max_runtime_asset_bytes`（默认 256 MiB，按纹理像素/网格顶点字节估算记账）
- 新增 `asset.release` 能力（接受 `runtime:` 键），允许主动回收不再引用的程序化资产；超额时返回 `QUOTA_EXCEEDED`（details 含 `limit/used/requested/resource`；错误码以 [ADR-0002](0002-single-capability-registry.md) 冻结表与 protocols §6 为准），防止单脚本耗尽宿主进程内存。

### 4. M6 能力三层扩展宪章与组件可见性规则

1. **废除按 `pureengine::` Rust 模块路径一刀切隐藏组件的规则**：改为维护显式 `INTERNAL_COMPONENTS` 隐藏集（仅包含 `EngineOwned`、`ScriptComponents`、`ScriptOwned` 等纯引擎基础设施）；`PureCollider2d` 等所有公开扩展组件默认可见、可反射、可被 `world.get`/`scene.snapshot` 读写；
2. **确立三层扩展准入标准**：
   - **第一层（核心原语）**：通用 ECS/资产/场景/时间/输入/日志/脚本/操作生命周期；
   - **第二层（扩展组件 + 只读查询能力）**：优先通过新 Rust Reflect 组件扩展领域模型（如 `PureCollider2d`），数据读写全部复用 `world.*`，仅补充必要的计算型只读查询（如 `collision.overlap_2d`）；
   - **第三层（预制快捷能力 / 糖衣层）**：仅当操作涉及“跨多实体事务”或“专用事件桥接”时方可新增独立工厂能力（如 `ui.button` 同步创建按钮节点与子文本并桥接 `ui_click`）；此类能力必须提供完整样式与父节点覆盖参数，且生成物必须完全兼容 `world.get`/`world.set`/`scene.snapshot`。

## 后果

- **收益**：堵住已知权限逃逸链与资源耗尽缺口，消除 `script` 死权限与 `fs.read` 僵尸标签；为 M6 物理、动画、UI 等扩展确立了不分裂数据模型的治理底线。
- **代价**：部分原有“免权限即可改全局时间/清世界/注输入”的脚本若调用上述控制类能力，需要在 `project.toml` 补写对应权限标签（属于受控 L2 权限收紧，需在变更日志与迁移说明中清晰交代）。
