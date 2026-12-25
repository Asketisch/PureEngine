# Web / WASM 导出与浏览器直连 TS 可行性调研（Spike）

- **状态**：调研草案 / 提案（2026-12-25，**未执行 `wasm32-unknown-unknown` 编译与浏览器实测**）
- **关联**：[ADR-0012](adr/0012-live-attach-extensions-and-distribution.md)、[roadmap.md](roadmap.md)

## 1. 目标

评估 PureEngine 在浏览器中运行并分发 Agent 制作的游戏原型的两条路线：

1. **路线 A（完整双宿主演进到 WASM）**：把 `pureengine` + `pureengine_lua` + `pureengine_js` 原样编入 `wasm32-unknown-unknown`。
2. **路线 B（浏览器直连 JS/TS 宿主，推荐后续立项）**：将 `pureengine`（Bevy 底座 + `CapabilityRegistry`）编译为 WASM，在浏览器侧直接用 `wasm-bindgen` 把 JS/TS 游戏脚本绑定到浏览器原生 V8/JavaScriptCore/SpiderMonkey 引擎上，绕开 C 嵌入式脚本引擎。

## 2. 当前工作区阻塞点（基于 `Cargo.toml` 核查）

| 依赖 / 特性 | 当前配置 | 对 `wasm32-unknown-unknown` 的阻塞 |
|---|---|---|
| `bevy 0.20.1` | 启用 `multi_threaded`、`file_watcher` | `file_watcher` 依赖操作系统 `notify` 后端；`multi_threaded` 在无 `atomics`/COOP+COEP 跨域隔离下无法启动多线程线程池。需要引入 `cfg(target_arch = "wasm32")` 分离特性，关闭 `file_watcher` 与默认 `multi_threaded`。 |
| `mlua 0.12.3` | 启用 `lua54`、`vendored`、`send` | `vendored` 编译原生 C 版 Lua 5.4（依赖 `setjmp`/`longjmp` 与 C stdlib），在 `wasm32-unknown-unknown` 上缺少默认 sysroot；需 `wasm32-wasip1` 或交叉 clang 工具链，或者干脆在 Web 目标裁剪 Lua 宿主。 |
| `rquickjs 0.15` | 启用 `loader`、`macro`、`parallel` | QuickJS 本身也是 C 代码，且 `parallel` 依赖多线程原语；在浏览器里内嵌第二套 JS 解释器还会带来体积膨胀与 GC 双重开销。 |
| `std::fs` / `path_guard` / `state_manager` | 直接读写本地 `.pure/`、`assets/`、`scripts/` | 浏览器无同步 POSIX 文件系统，需要抽象虚拟文件系统/Memory/IndexedDB/HTTP `AssetReader` 适配层。 |
| 本地 IPC / `--control-socket` | Unix Domain Socket / CLI stdio | 浏览器不支持 Unix Socket；如需远程调试/Attach，需走 WebSocket 或 `postMessage` 传输 JSON-RPC 行。 |

## 3. 建议架构（路线 B：浏览器原生 JS/TS 桥接）

```text
Browser Main Thread (JS/TS game script, ES modules)
        │  wasm-bindgen (JSON / typed facade matching pureengine.d.ts)
        ▼
pureengine_web.wasm (pure_spec + pureengine, no mlua, no rquickjs, no file_watcher)
        │  bevy 0.20.1 + WebGL2 / WebGPU canvas
        ▼
HTML5 Canvas / WebAudio / Virtual FS (fetch + Memory)
```

优势：

1. 零 C 解释器交叉编译负担，保留 `pure_spec` 零 Bevy 与单一 `CapabilityRegistry` 契约不变；
2. JS/TS 游戏脚本在浏览器中以原生 JIT 速度运行，`pure types` 生成的 `pureengine.d.ts` 可直接复用；
3. `PureExtension` Rust Trait（ADR-0012）允许将来通过独立的 `pureengine_web` crate 组装宿主而无需修改核心 `engine.rs`。

## 4. 前置条件与验收计划（待后续独立里程碑执行）

1. 将 `bevy` 的 `file_watcher` / `multi_threaded` 移出必选列表，改为桌面 target 的条件特性；
2. 抽离 `ProjectStore` / `ArtifactFs` trait 隔离 `state_manager` 与 `data_store` 的同步 `std::fs` 调用；
3. 新增 `crates/pureengine_web` 原型 crate，仅依赖 `pure_spec` + `pureengine`（不含 `mlua`/`rquickjs`），在真实浏览器（Chromium/WebGL2）完成 `hello_2d_ts` 跑通与首帧截图验收。

## 5. 明确未完成项声明

- 本调研未修改任何 `Cargo.toml` 特性或新增 `wasm32` 目标构建；
- 未安装 `wasm32-unknown-unknown` target 或 `wasm-bindgen-cli`；
- 未在浏览器中验证 WebGPU/WebGL2/WebAudio 行为。
