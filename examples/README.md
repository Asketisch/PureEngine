# Examples

| 目录 | 维度 | 语言 | 入口 |
|---|---|---|---|
| `hello_2d_lua` | 2D | Lua | `scripts/main.lua` |
| `hello_2d_js` | 2D | JS | `scripts/main.js` |
| `hello_2d_ts` | 2D | TS | `scripts/main.ts` |
| `hello_3d_lua` | 3D | Lua | `scripts/main.lua` |
| `hello_3d_js` | 3D | JS | `scripts/main.js` |
| `hello_3d_ts` | 3D | TS | `scripts/main.ts` |

每个示例先 `cd <dir>`，再运行：

```bash
pure check
pure test
pure run --no-render --frames 5   # 无渲染冒烟
pure run --headless --frames 30   # GPU 离屏（需图形环境）
```

或用脚手架生成同类项目：`pure init <name> --lang lua|js|ts --dim 2d|3d`。
