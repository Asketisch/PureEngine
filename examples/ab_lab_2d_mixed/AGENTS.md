# ab_lab_2d_mixed — 大规模 A/B 实验与全链路解析示例（ADR-0008）

演示如何在同一项目中同时运行正交数值实验与混合特性槽位实验（TS Riblet + 隔离 Rust ECS 子 crate），全程零反向引用主干：

```bash
pure --project examples/ab_lab_2d_mixed exp check --strict
pure --project examples/ab_lab_2d_mixed exp flow trace --from combat:enemy_killed --format mermaid
pure --project examples/ab_lab_2d_mixed exp flow slice --from combat:enemy_killed --player u_42
pure --project examples/ab_lab_2d_mixed exp flow audit --budget
pure --project examples/ab_lab_2d_mixed exp flow view --out examples/ab_lab_2d_mixed/.pure/flow.html
pure --project examples/ab_lab_2d_mixed exp verify --pairwise --max-steps 5
```
