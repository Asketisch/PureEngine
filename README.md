# PureEngine

> **Agent 友好的 2D / 3D 游戏引擎**：Rust 内核建在 Bevy 之上，Lua / JS / TS 写玩法，引擎的每一项能力都是一个可发现、可调用、带 Schema 的操作。

打开这页的人通常想知道三件事：这是什么、Agent 怎么用它闭环验证、下一步读哪份文档。总体规划（愿景、原则、范围、里程碑、后续路线与待决事项）见 [docs/roadmap.md](docs/roadmap.md)；本文只做项目描述与导航，不复述契约数字。

| 项 | 值 |
|---|---|
| 内核 | Rust（Bevy 0.20 底座之上自研操作面，不自研渲染器） |
| 脚本 | Lua 5.4 · JavaScript / TypeScript（QuickJS + oxc 类型剥离） |
| 操作面 | 能力注册表 → CLI `pure` · JSON-RPC(stdio) · MCP · 脚本全局 `engine`，四前端同一契约 |
| 运行模式 | `windowed`（窗口游玩）· `headless`（无窗口 GPU 验证/截图）· `no_render`（无 GPU 逻辑测试） |
| 平台 | macOS / Linux / Windows 桌面；无 GPU 环境可用 `no_render` |
| 许可证 | MIT OR Apache-2.0（与 Bevy 一致） |

## 这是什么

一个用文本与 JSON 就能发现、操作、验证并迭代 2D/3D 游戏的引擎。Agent 不用打开编辑器：向注册表问「你能做什么」拿到带 Schema 的清单，用 JSON 调用能力并得到结构化结果或带修复建议的错误，无窗口推进 N 帧、截图、读文本预览来验证改动。玩法用 Lua/JS/TS 写，脚本出错不拖垮引擎，改文件即热重载；人也可以直接写 Rust 系统获得原生性能。

## 核心特性

- **一个接口**：CLI、JSON-RPC、MCP、脚本共用同一份能力注册表，Schema、错误、权限与统计同源；
- **可发现**：`system.capabilities/describe/schema` 自描述，示例经 Schema 校验；
- **会解释的错误**：`{code, message, hint, details}`，参数错误带字段路径，拼错给候选；
- **可验证**：无头运行、确定性单步、截图（PNG+ASCII 预览+主色）、结构化日志环；
- **不会崩且默认安全**：handler panic 捕获为 `INTERNAL`；脚本独立 VM、超时与内存上限、最小权限标签、路径域与配额约束。

## Agent 如何闭环

```text
发现  pure caps / system.capabilities        → 知道能做什么、参数是什么
调用  pure call 或 JSON-RPC / MCP            → 结构化结果或可行动错误
验证  无头/无渲染推进帧 → 查询世界 → 截图读像素统计   → 自己判断改动是否成立
迭代  改脚本（热重载）/ 改世界 → 重跑验证           → 出错定位到脚本与字段
```

## 架构一图

```text
操作面   pure CLI · JSON-RPC(stdio) · MCP · Lua · JS/TS
            │  全部由同一份 Capability 注册表驱动
pure_spec  能力注册表 · 错误 · RPC 类型（不依赖 Bevy）
pureengine 引擎核心：帧循环 / 上下文 / 反射 JSON / 脚本宿主协议 / 能力实现
pureengine_lua · pureengine_js  两种语言的脚本宿主
Bevy 0.20  ECS · 反射 · 资产 · 场景 · 2D/3D 渲染 · 窗口/输入 · UI · 音频
```

设计原则、范围边界与里程碑见 [docs/roadmap.md](docs/roadmap.md)；架构细节见 [docs/architecture.md](docs/architecture.md)。

## 快速开始

```bash
pure init my-game --lang ts --dim 2d   # 生成项目（清单 + 入口脚本 + AGENTS.md）
cd my-game && pure check               # 静态校验，不启动渲染器
pure run --headless --frames 60        # 无头运行并输出 JSON 摘要
pure caps                              # 列出全部能力（计数以此为准）
```

### Cocos 式本地自编译模拟器（改脚本免编 Rust）

```bash
./scripts/build-simulator.sh           # 仅改引擎层时执行一次（Windows: .\scripts\build-simulator.ps1）
                                       # macOS 可加 --bundle-app 生成 PureSimulator.app
./dist/simulator/<target>/pure-simulator examples/hello_2d_ts   # 或 pure sim examples/hello_2d_ts
```

模拟器自带引擎指纹缓存（`fingerprint.txt`）：只要不改 Rust 引擎层（`Cargo.toml`/`Cargo.lock`/`crates/*/src/**`），重跑构建脚本会在 1 秒内直接跳过。日常修改 `.lua`/`.js`/`.ts`（默认内存覆盖 `clean_on_reload = true`）、`assets/`（release 也开启文件监听）以及 `project.toml`（自动 Relaunch 或按 `Shift+F5`）均无需重新编译。快捷键：`F3` HUD、`F5` 热重载、`Shift+F5` Relaunch、`F6` 暂停、`F7` 单步、`F8` 切换分辨率、`F9` 错误面板、`F12` 截图。

六套示例（2D/3D × Lua/JS/TS）在 `examples/hello_{2d,3d}_{lua,js,ts}/`，各自带操作入口说明。当前实现状态以 [docs/status.md](docs/status.md) 为准（能力数以 `pure caps` 输出为准）。

## 文档导航

| 文档 | 内容 |
|---|---|
| [docs/roadmap.md](docs/roadmap.md) | 总体规划：愿景、原则、范围、里程碑、后续路线、待决 |
| [docs/architecture.md](docs/architecture.md) | 系统架构：crate 边界、帧管线、上下文与安全边界 |
| [docs/capabilities.md](docs/capabilities.md) · [technical/capability-spec.md](docs/technical/capability-spec.md) | 能力契约与逐项规格 |
| [docs/reflect-json.md](docs/reflect-json.md) | 组件 JSON、实体引用与反射编解码 |
| [docs/scripting.md](docs/scripting.md) · [docs/cli-and-mcp.md](docs/cli-and-mcp.md) · [docs/project-format.md](docs/project-format.md) | 脚本宿主、CLI/MCP、项目清单与权限 |
| [docs/status.md](docs/status.md) | 当前实现状态（现行口径单表） |
| [docs/tradeoffs.md](docs/tradeoffs.md) · [docs/evolution.md](docs/evolution.md) · [docs/adr/](docs/adr/README.md) | 取舍台账、演进流程、架构决策记录 |
