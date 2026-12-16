# project.toml 格式设计

## 1. 目的与边界

`project.toml` 是项目唯一的机器可读入口配置，描述：

- 项目名称、版本、入口脚本和维度；
- 窗口；
- 脚本权限与运行时约束；
- 时间与渲染默认值。

它不是存档格式，也不是任意脚本配置仓库。未知字段必须拒绝，避免拼写错误被静默忽略。

## 2. 完整结构

```toml
[project]
name = "my-game"                 # 必填
entry = "scripts/main.lua"       # 必填，相对项目根
version = "0.1.0"                # 默认 "0.1.0"
description = ""                 # 默认 ""
dimension = "2d"                 # "2d" | "3d"，默认 "2d"

[window]
title = "my-game"                # 可选，默认项目名
width = 1280                     # 默认 1280
height = 720                     # 默认 720
resizable = true                 # 默认 true
vsync = true                     # 默认 true
transparent = false              # 默认 false

[permissions]
grants = []                      # 脚本权限标签；"*" 表示全部（不建议）

[scripts]
entries = []                     # 额外入口脚本
timeout_ms = 1000                # 单次脚本回调预算
memory_mb = 64                   # 每 VM 内存上限（MiB）
watch = true                     # 文件变化热重载
max_errors = 50                  # 错误记录上限

[time]
max_delta = 0.25
fixed_delta = 0.016666666666666666
time_scale = 1.0

[render]
msaa = "off"                     # off | sample2 | sample4 | sample8
power_preference = "high"        # low | high
```

## 3. 字段语义

### 3.1 `[project]`

| 字段 | 必填 | 默认 | 说明 |
|---|---:|---|---|
| `name` | 是 | — | 项目名；窗口默认标题亦使用它 |
| `entry` | 是 | — | 入口脚本，必须是项目内相对路径 |
| `version` | 否 | `0.1.0` | 项目版本字符串，不参与兼容性判定 |
| `description` | 否 | 空 | 项目说明 |
| `dimension` | 否 | `2d` | `2d` 或 `3d`；仅驱动模板、检查提示和默认假设，不禁止另一维度类型 |

### 3.2 `[window]`

| 字段 | 默认 | 说明 |
|---|---|---|
| `title` | 项目名 | 窗口标题 |
| `width` | 1280 | 逻辑宽度 |
| `height` | 720 | 逻辑高度 |
| `resizable` | true | 是否可调整 |
| `vsync` | true | 是否垂直同步；headless 下不影响窗口，但可影响呈现模式配置 |
| `transparent` | false | 窗口透明 |

本节仅在 windowed 模式真正创建窗口。headless/no_render 不应因窗口配置缺失而失败，但仍应校验数值范围。

### 3.3 `[permissions]`

`grants` 是字符串数组。合法标签：

| 标签 | 允许的能力类别 |
|---|---|
| `fs.read` | 读取项目外或受控文件 |
| `fs.write` | 截图、保存场景、写文件 |
| `net` | 网络访问（v1 尚无具体能力） |
| `process` | 子进程（v1 尚无具体能力） |
| `script` | 运行时加载、卸载、重载、求值脚本 |
| `engine.control` | 暂停、恢复、单步、退出、改窗口 |

`*` 匹配全部标签，仅用于本地模板或明确受信任的项目；`pure check` 应给出警告或至少在文档中提示风险。

注意：脚本权限判断发生在 Capability 调用层。宿主沙箱本身不应成为唯一防线；即便宿主被绕过，引擎入口仍应检查权限。

### 3.4 `[scripts]`

| 字段 | 默认 | 说明 |
|---|---|---|
| `entries` | `[]` | 额外入口，按声明顺序在主入口之后加载 |
| `timeout_ms` | 1000 | 单次回调预算；不是脚本总运行时间 |
| `memory_mb` | 64 | 每 VM 内存上限；具体计量由宿主实现定义 |
| `watch` | true | 是否轮询文件变化并热重载 |
| `max_errors` | 50 | `script.errors` / 会话错误保留数量 |

入口脚本 ID 使用项目相对路径并统一 `/`。重复入口应被检查逻辑报告。

### 3.5 `[time]`

| 字段 | 默认 | 说明 |
|---|---:|---|
| `max_delta` | 0.25 | 单帧游戏时间增量上限，单位秒 |
| `fixed_delta` | 1/60 | 固定步长与 `app.step` 默认步长 |
| `time_scale` | 1.0 | 虚拟时间相对速度 |

字段值必须为有限数。`0`、`负数`、NaN、Infinity 的处理应在解析或检查阶段明确拒绝/修正，并用测试固定，不能依赖 Bevy 后续行为。

### 3.6 `[render]`

| 字段 | 默认 | 说明 |
|---|---|---|
| `msaa` | `off` | 全局默认多重采样；相机级 `Msaa` 组件可覆盖 |
| `power_preference` | `high` | GPU 功耗偏好：`low` 或 `high` |

## 4. 路径规则

### 4.1 项目内路径

- 入口脚本：相对项目根；
- 额外脚本：相对项目根；
- 静态资产：相对 `<project.root>/assets`；
- 截图默认路径：相对项目根下的 `.pure/screenshots/frame-<NNNNNN>.png`；
- `scene.save` 的相对路径：以项目根为基准（无项目时以当前目录为基准）。

### 4.2 拒绝规则

以下情况应拒绝或由 `pure check` 报错：

- 绝对路径出现在本应相对的字段；
- 任何包含 `..` 并逃逸基准目录的路径；
- 入口脚本不存在或扩展名不受支持；
- 资产路径逃逸资产根；
- 输出路径覆盖引擎源文件或清单文件（至少应列为高风险检查项）。

实现状态：`Project::check` 当前覆盖未知权限、入口存在性、扩展名和相对路径等基础检查；资产根逃逸主要由 `asset.check_path` 在运行时拒绝。评审后应统一到一个路径安全模块，避免各能力各自实现边界规则。

## 5. 加载与校验流程

加载分两阶段：

1. **解析阶段**：读取 TOML、拒绝未知字段、应用默认值、报告错误行号；
2. **项目检查阶段**：结合文件系统检查入口、扩展名、权限标签等。

`Project::parse` 只做结构解析；`Project::check(root)` 做文件相关检查。CLI 的 `pure check` 可在此基础上增加语法、资产与权限一致性检查。

错误输出模型：`ProjectProblem { severity, path, message, hint? }`。`error` 级问题应导致 `pure check` 非 0 退出；`warning` 仅提示。

## 6. 运行时生效范围

| 配置 | 生效时机 |
|---|---|
| 窗口 | Engine 构建时 |
| MSAA、power preference | Engine 构建时 |
| `time.max_delta/time_scale/fixed_delta` | 构建后写入 Bevy Time 资源 |
| 脚本 entries 与 watch | 构建时建立 Hub，首次帧前加载入口 |
| `timeout_ms/memory_mb/max_errors` | 宿主创建/错误记录时 |
| permissions | 每次脚本 Capability 调用时实时判断 |

运行时能力（如 `time.set_scale`）只修改当前会话状态，不回写 `project.toml`。

## 7. 模板生成

`manifest_template(name, entry, dimension)` 生成规范清单。模板字段必须与 `Project` 的反序列化结构保持一致，并受往返测试保护（生成文本能再次解析且关键字段一致）。

## 8. 兼容性与迁移

- 新增可选字段时提供默认值；
- 删除字段属于破坏性变更，应更新模板并提供迁移说明；
- 字段重命名必须同时考虑旧项目；
- `dimension` 不得作为运行时禁用另一维度类型的理由；
- 权限标签新增时应更新 `permission::ALL`、检查逻辑、文档与测试。

## 9. 待决策项

1. `scripts.entries` 的加载失败是否阻止主入口运行；
2. 权限中的 `*` 是否允许在模板中生成；
3. 数值字段的范围校验是在解析期还是检查期报错；
4. 资产路径是否允许子资源标签（如 `model.glb#Scene0`）的统一规范；
5. 输出类路径（截图、场景保存）的根目录与逃逸规则是否统一使用同一帮助函数。
## 10. 项目脚本检查

`pure check` 编译检查 Lua 并使用 oxc 解析 JS/TS，不执行顶层语句，同时检查测试目录脚本、重复入口及时间配置。`fixed_delta` 与 `max_delta` 必须是正的非零可表示时长，`time_scale` 必须非负且能表示为有限 f32。引擎构建时执行同样校验。

脚本入口、`script.load`、热重载及测试脚本读取会将项目根与目标规范化，拒绝绝对路径、`..` 和解析后越出项目根的符号链接。测试目录中的内部符号链接可以使用，循环目录只遍历一次。
