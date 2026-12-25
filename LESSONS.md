# 开发中的经验

## 脚本宿主与回归测试

**修改脚本值转换后，运行对应宿主的内存、超时和异常路径测试。**

- 2026-12-16 本轮将 JSON `null` 映射为 JS `null` 后，QuickJS 内存上限测试的异常文本变为 `null`，原有内存错误测试失败。宿主现在保留空异常的事实，并提示可能发生内存分配失败。
- 通过 `cargo test -p pureengine_js --test host` 检查内存限制和常规值转换，不只运行新增的数组测试。
- Seen 1× (2026-12-16)。

## 文档编辑

**编辑既有文档前，先用 grep 取回要替换文本的确切原文，不要凭记忆重构锚点。**

- 2026-12-16 第二轮架构自省中两次 Edit 因凭记忆书写锚点失败：一次把 tradeoffs 总表 T-17 行的列内容记错（把"主要代价"列当成"一句话理由"列），一次把 project-format `[limits]` 标题的"会话资源配额"写成"会话配额"。改用 grep 取回原文后均一次成功。
- Seen 2× (2026-12-16)。

## Lua 空表标记与代理路径

**所有 Lua→引擎入口都须经过 `strip_markers`，且 `__pure_array`/`__pure_object` 必须强制空容器类型。**

- 2026-12-25 多类型游戏压测中发现：`pureengine_lua` 的 `install_group_proxies` 漏调 `strip_markers`（E-17），导致 `engine.data.set` 写入字面 `__pure_array`/`__pure_object`；新增回归测试又捕获 `strip_markers` 对 `engine.array({})` 仅剥离外层而保留 `mlua` 产出的 `JsonValue::Object({})`（E-17b）。现在 `strip_markers` 显式把空对象转 `[]`（`__pure_array`）、空数组转 `{}`（`__pure_object`）。
- Seen 1× (2026-12-25)。

## Workspace 增量验证

**多 crate 依次执行 `cargo test -p <crate>` 会因 feature 统一集合不同重复编译 Bevy。**

- 2026-12-25 在 4 vCPU VM 上，先改 `Cargo.toml`（如 `float_roundtrip`）再依次跑 `pureengine_js`/`pureengine_lua`/`pureengine` 会触发多次 Bevy 重编；应合并单次构建命令或尽量在单轮统一跑完。
- Seen 1× (2026-12-25)。
