# 线协议与数据格式

## 1. JSON-RPC（stdio，每行一个对象）

### 1.1 请求

```json
{"jsonrpc":"2.0","id":1,"method":"world.spawn","params":{"components":{"Camera2d":{}}}}
```

| 字段 | 必填 | 类型 | 规则 |
|---|---|---|---|
| `jsonrpc` | 否（缺省按 2.0） | string | 忽略版本值，不校验 |
| `id` | 否 | number(int64) 或 string | 缺失 = 通知；只能是整数或字符串，其他类型解析失败 |
| `method` | 是 | string | 见映射表 |
| `params` | 否 | 任意 JSON | 缺失视为 `null` |

### 1.2 方法映射

| method | 目标能力 | params 形态 |
|---|---|---|
| `capabilities` | `system.capabilities` | 同目标参数 |
| `describe` | `system.describe` | 同上 |
| `schema` | `system.schema` | 同上 |
| `ping` | `system.ping` | 同上 |
| `call` | `params.capability` 指定 | `params.params` 原样转发，缺失为 null |
| 其他 | 方法名本身即能力名 | 整个 `params` 即参数 |

未知能力名返回 `UNKNOWN_CAPABILITY` 且附建议列表。

### 1.3 响应

成功：`{"jsonrpc":"2.0","id":<原样>,"result":<值>}`，无 error 字段。
失败：`{"jsonrpc":"2.0","id":<原样>,"error":{"code":<int>,"message":"<code_label>: <消息>","data":<EngineError JSON>}}`。

通知不产生响应（见 capability-spec 第 9 节的边界说明）。协议解析错误 `id` 为 null，与请求一同排队，以保持先前 Pending 的响应顺序。

### 1.4 时序

```text
client                    engine(frame)
  |  req A (step)            |
  |------------------------->| serve → Pending(Step)
  |                          | {status:pending} 不回 client（RPC 层等待最终结果）
  |  req B (query)           |   queued in inbox
  |------------------------->|
  |                          | advance… → reply A(time.info) → serve B → reply B
  |<-------------------------|
```

两段式例外：直连调用（进程内 handler、脚本 `engine.call`）会拿到 `{status:"pending",...}` 占位，前端封装需按能力名识别并等待后续事件或最终结果；不得把占位当最终结果校验。

## 2. Schema 文档（`system.schema` 输出）

```json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "PureEngine capability registry",
  "capabilities": [ CapabilitySpec… ],
  "groups": { "world": ["world.clear", "world.count", …] },
  "errors": [ {"code":"INVALID_PARAMS","json_rpc":-32602,"doc":"…"}, … ]
}
```

`CapabilitySpec.params` 为该能力参数的类型 JSON Schema（`()` 能力省略该字段）；无 result 时该字段同样由 schemars 生成。

## 3. 场景快照格式（`pureengine.snapshot` v1）

见 [capability-spec.md](capability-spec.md) 第 10 节。补充约束：

- `format` 当前写出 `pureengine.snapshot`，`version` 写出 1；恢复目前只校验 `entities`，尚未严格校验 format/version；
- `entities` 按生成顺序排列，恢复分两遍处理，因此父行可以出现在子行之后；
- 实体 ID 是快照内临时键，不具跨恢复稳定性；ID 语义仅用于映射和父子关系；
- 句柄值沿用 codec 输出（路径或 `runtime:` 键）。运行时键跨进程恢复必然失效，这是已知限制，文档需在模板中警示；
- 文件落盘为格式化 JSON（2 空格缩进），结尾不强制换行。

## 4. `project.toml` 线格式

权威定义见 [project-format.md](../project-format.md)。此处补充校验矩阵：

| 检查 | 时机 | 失败表现 |
|---|---|---|
| TOML 语法错误 | 解析 | `ProjectProblem{severity:error, path:"project.toml"}` + 行号提示 |
| 未知字段（各节 deny_unknown_fields） | 解析 | 同上 |
| 必填 `project.name/entry` 缺失 | 解析 | 同上 |
| 入口文件不存在/扩展名不支持/绝对路径 | `check` | error（附相对路径要求） |
| 权限标签未知 | `check` | warning（合法标签列表） |
| 时间数值范围 | `check` | 正有限的 `fixed_delta`/`max_delta` 和非负有限的 `time_scale` |

## 5. 脚本事件线格式

事件载荷均为 JSON 对象，由 Hub 投递给语言宿主后再转译：

| 事件 | 载荷字段 |
|---|---|
| `init` | `{}`（正常）或 `{"late": true}`（迟加载） |
| `update` | `{"dt": f64, "elapsed": f64, "frame": u64}` |
| `screenshot` | 与 `ScreenshotInfo` 相同结构 |
| `ui_click` | `{ "entity": "1v0" }` |
| `key_down` | `{"key": "KeyW", "logical": <值或展开后的字符>, "text"?: string, "repeat": bool}`；`logical` 对 Character 变体展开为字符串，否则保留反射 JSON（如 `{"Character":"w"}` 已展开、其余变体原样） |
| `key_up` | `{"key": "KeyW"}`（不带 text） |
| `mouse_move` | `{"x","y","dx","dy"}`，delta 缺失时为 0 |
| `mouse_down/up` | `{"button": <反射 JSON>}` |
| `wheel` | `{"x","y","unit"}` |
| 原始消息名 | codec.to_json 输出（如 `KeyboardInput` 全字段） |

## 6. 错误线格式

```json
{
  "code": "INVALID_PARAMS",
  "message": "unknown field `transation` for `Transform`",
  "hint": "did you mean `translation`?",
  "details": { "path": "components.Transform", "fields": ["translation","rotation","scale"] }
}
```

`details.path` 的拼写规则：用 `.` 连接字段名，数组下标用 `[i]`。例如 `snapshot.entities[2].components.Transform.translation`。

常见 details 键：

| 键 | 出现于 |
|---|---|
| `path` | 参数错误、反射错误、场景恢复逐行错误 |
| `schema` | 注册表参数解码失败 |
| `fields` | 未知结构体字段 |
| `suggestions` / `candidates` | 未知能力/类型名、歧义短名 |
| `kind` / `value` | `not_found` 类错误 |
| `permission` | 权限拒绝 |
| `current` | `STALE_ENTITY` 且索引已被复用 |
| `language/event/fatal/line/column/source_line` | `SCRIPT_ERROR` |
| `os_error` | `IO` 错误 |
