# 架构自省后续工程对齐路线图

本文记录 2026-12-16 架构自省后已定稿的设计修订（[ADR-0002](adr/0002-single-capability-registry.md)–[ADR-0006](adr/0006-security-boundaries-and-extension-layers.md)）及其**代码层对齐顺序与验收门槛**。

> **现状与目标区分**：当前工作区已验证代码基线以 [status.md](status.md) 为准（M0–M5、80 个能力）。以下工作项均为已定稿设计向代码的对齐计划，在对应测试通过前不得将修订目标宣称为当前代码行为。

---

## 第一阶段：安全边界、契约门禁与数据模型硬伤修复（P0/P1 安全与 L2 契约对齐）

### 1.1 权限矩阵与路径域防提权（[ADR-0006](adr/0006-security-boundaries-and-extension-layers.md)）

- 移除不可达的 `script` 权限标签；将 `script.load/unload/reload/eval/clear_errors` 收敛为 `ControlPlaneOnly`（`Origin::Script` 一律拒绝）；
- 将 `time.set_*`、`app.set_window`、`render.set_*` 纳入 `engine.control`；新增 `world.admin`（`world.clear`/`world.set_resource`/`scene.restore`）与 `input.inject`（`input.key/mouse_*/release_all`/`ui.click`）；将 `fs.read` 绑定至 `asset.files` 与文件类 `asset.inspect`；
- 统一 `path_guard` 服务，锁定 `fs.write` 输出域并硬拒绝覆写 `project.toml`/`AGENTS.md`/`scripts/`/`tests/`/`assets/`（含符号链接逃逸检查）；
- 落地 `project.toml` `[limits]` 会话配额与 `asset.release` 能力，在 `RuntimeAssets` 使用 `UntypedAssetId` 键并计入字节预算。
- **反假绿验收**：构造 `grants = ["fs.write"]` 脚本尝试覆写 `scripts/main.lua` 与 `project.toml`（必须被拒）、无权限调用 `world.clear`/`time.set_scale`/`input.key`（必须 `PERMISSION_DENIED`）、超限分配 4096×4096 纹理（必须被配额拦截而非 OOM）。

### 1.2 反射 JSON、快照与注册门禁（[ADR-0002](adr/0002-single-capability-registry.md)、[ADR-0003](adr/0003-reflection-json-and-script-components.md)）

- 在 `pure_spec` 集中执行 `requires`（`window`/`render`/`assets`/`audio`）前置拦截；按 `INTERNAL_COMPONENTS` 显式隐藏集替换 `pureengine::` 前缀硬编码，使 `PureCollider2d` 等公开扩展组件可见；
- `classify` 改为对可用 `ReflectComponent` 按需注册 `ComponentId`；
- Codec 写入用类型化 `ResolvedValue` 替代 JSON 哨兵字符串，将 `List`/`Set` 改为 RFC 7396 整体替换（附 L2 迁移说明），彻底禁止 `$asset` 占位输出；
- 实现 `world.remove` 依赖预检原子性、`scene.snapshot` 保留空层级实体、`scene.restore` 经反射重映射组件内 `Entity` 字段；
- 支持 `script:<Name>` 显式前缀与“仅针对非隐藏公开类型”的拼写保护，并规划可选脚本组件声明文件。
- **反假绿验收**：`List` 删减对象元素不再发生跨索引字段残余混并；`scene.restore` 含组件内部 `Entity` 引用指向映射后的新实体 ID；首次使用未进白名单的冷门 Bevy `ReflectComponent` 可直接 `spawn`。

---

## 第二阶段：统一七阶段主干管线、控制旁路与异步闭环（[ADR-0005](adr/0005-agent-verification.md)）

- **替换 `First` 单阶段循环**：直接以七阶段管线为主干（不做旧/新双轨），完成 Phase 1（控制旁路 + RPC + 时间决策）→ Phase 2（TimeSystems）→ Phase 3（输入同步 + 按 `SubscribedEvents` 按需 Tap）→ Phase 4（脚本 `update` + 受控 Rust 系统，`sim_step++`）→ Phase 5（`TransformPropagate`/UI）→ Phase 6（`world_rev++` + 稳定点结算 + `world.observe` + 异步事件 + 热重载）→ Phase 7（绑定 `(session_id, world_rev)` 的渲染读回）；
- **`collision.overlap_2d` 对齐**：在 Phase 5 后直接消费 `GlobalTransform`，移除手算祖先变换链；
- **异步双契约与控制旁路**：`CapabilitySpec` 增加 `execution`、`accepted` Schema 与 `behavior` 元数据；实现 `operation.status`/`operation.cancel` 与只读旁路；脚本侧 `asset.load`/`scene.spawn` 不再阻塞 RPC 槽位，并在 Phase 6 发射 `operation_completed` / `asset_loaded` / `asset_load_failed` / `scene_spawned`；
- **上下文安全拆分**：逻辑拆分 `Session` 为 5 子模块，VM 回调期 bridge 剥离 `*mut ScriptHub` 视图，所有跨资源守卫改用 RAII `Drop` 并支持 `world_tainted` 标记。
- **反假绿验收**：同帧 `input.key` 在当帧使 `input.state` 与 `key_down` 同时可见；刚修改父级 `Transform` 同帧即反映在 `GlobalTransform` 与 `collision.overlap_2d`；100 帧步进状态严格一致且截图绑定 `world_rev`；30s 慢加载期间 `system.ping` 与 `operation.cancel` 零阻塞立即返回；handler panic 后 `Session`/`ScriptHub`/`vm_busy` 自动恢复。

---

## 第三阶段：脚本生命周期、前端控制面与性能原语（A-08 / A-09 / A-10）

- **热重载闭环**：允许 `Error` 态脚本在源码或依赖模块变化时自动重载恢复；`ScriptHost::watched_files` 上报 `require`/`import` 依赖树；支持先校验候选后切换、新增 `unload` / `reload` 钩子与 `ScriptOwned` 归属清理；明确 JS callbacks 结尾排空微任务与 Lua 空表 `{}` 按 Schema 消歧规范；
- **MCP & 批量原语**：在 `cli-and-mcp.md` 区分 Control Plane 工具后，将 `pure mcp` 默认行为切换为持久暂停会话（兼容期提供过渡提示与 `--oneshot` 选项）；实现 `world.batch` 批量写事务原语，减少跨语言往返。
- **反假绿验收**：脚本改错进入 `Error` 后修复保存自动恢复；改 `scripts/lib/util.ts` 自动重载引用它的入口；重载后实体数不翻倍；Lua 空表传入数组字段不再报 object 类型错误。

---

## 第四阶段：依证据演进（仅在测量阈值触发后启动）

采集 Pending 等待时长、`world.query` 扫描耗时与反射构造耗时：仅当遥测确认单一串行 `asset.load` 等待占比 >50% 时，评估只读资产多 `op_id` 并行队列（L3）；仅当反射或全表扫描超过帧预算 10% 时，按 [evolution.md](evolution.md) 案例 B 引入“反射兜底 + 热点 Fast Path / 组件索引”。
