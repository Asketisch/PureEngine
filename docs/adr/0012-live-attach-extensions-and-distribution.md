# ADR-0012: 实时模拟器 Attach、Rust 扩展 SDK、版本兼容性与分发调研

- **状态**：已采纳并实现核心项 [V0 非GPU]（2026-12-25，L1/L2）；Web/WASM 仅调研未实测
- **决策范围**：`pureengine::engine::PureExtension`、`project.rs`、`simulator.rs`、`pureengine_cli/src/attach.rs`、`sim_runner.rs`、`main.rs`
- **关联**：[ADR-0002](0002-single-capability-registry.md)、[ADR-0006](0006-security-boundaries-and-extension-layers.md)、[web-wasm-spike.md](../web-wasm-spike.md)

## 背景

Sprint 1–3 已补齐 Agent 感知、验证与程序化创作能力。在工程协同、外部扩展与分发侧仍存在四个收口项：

1. Agent 无法直接附着到开发者正在运行预览的 `pure sim` 进程检查/操控现场；
2. 第三方 Rust 插件缺少稳定的注册 Trait，必须直接改写 `engine.rs` 与 `caps/mod.rs`；
3. `project.toml` 缺少引擎版本与清单 Schema 版本兼容性校验；
4. MCP 持久会话在暂停空闲时仍以 16 ms 周期轮询唤醒，且缺少对 Web/WASM 导出路径的诚实评估。

## 决策

1. **Live Simulator Attach（`attach.rs`）**：
   - `pure sim` / `pure-simulator` 新增 `--control-socket <PATH>`；在 Unix 平台绑定 `0600` 权限的 Unix Domain Socket，并生成 `0600` 权限的 `<socket>.token` 随机令牌文件；客户端首行必须提交 `{"auth":"<token>"}`。
   - 代理线程为每个请求改写唯一递增内部 `id` 并回填原始 `id`，零侵入复用 `Hosts::{rpc_in, rpc_out}`，完整保留单 Pending 串行与 Phase 1 旁路语义。
   - `pure call --attach <SOCKET>` 与 `pure mcp --attach <SOCKET>`（含可选 `--token` / `PURE_ATTACH_TOKEN`）直接操控运行中模拟器；MCP `initialize` 汇报 `"session_mode": "attached"`。非 Unix 平台返回显式不支持错误 boundary。
   - 模拟器窗口新增快捷键 `F10`（快速固定检查点书签 `state.checkpoint`）与 `F11`（手动导出黑匣子事故包 `replay.dump_incident`）。
2. **`PureExtension` Rust Trait**：
   - 在 `pureengine::engine` 导出 `pub trait PureExtension: Send + Sync`（`name` / `register_types` / `register_capabilities`），通过 `Hosts::extensions` 在 `Engine::build` 阶段注入全模式共享注册表与 `TypeRegistry`。
   - 外部扩展注册的反射组件与能力自动进入 `TypeIndex`、`system.describe`、MCP 与 `CheckpointV1` 恢复链路。
3. **`project.toml` 兼容性字段**：
   - `[project]` 新增可选 `engine_version` 与 `schema_version`（保留 `deny_unknown_fields`）。`Project::check` 在 `schema_version != 1` 或轻量 semver 不匹配时输出 warning 诊断。
4. **MCP 暂停空闲唤醒优化**：
   - `mcp::serve` 仅在本地会话非暂停或有 `Pending`（`!s.paused || s.busy()`）时使用 `recv_timeout(16ms)`，否则（暂停空闲 / `oneshot` / `attached`）阻塞等待 `line_rx.recv()`，消除空转。
5. **Web / WASM 路线评估**：
   - 详尽阻塞点与「浏览器原生 JS/TS 宿主桥接」推荐架构见 [web-wasm-spike.md](../web-wasm-spike.md)；明确标注未执行 `wasm32` 编译与浏览器实测。

## 取舍与后果

- Unix Domain Socket + 随机 token 限制了攻击面于同机同用户进程；Windows Named Pipe 留待后续跨平台补充。
- `PureExtension` 面向 Rust 嵌入方，当前仍需静态链接编译（不引入不稳定动态库 ABI）。
