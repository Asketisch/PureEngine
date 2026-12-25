// Isolated Rust ECS experiment module (scanned by `pure exp check` via `syn`).
// Core workspace crates never depend on this crate.

pub struct Transform;
pub struct BountyMark {
    pub active: bool,
}
pub struct Query<T>(core::marker::PhantomData<T>);

#[pure_exp_stage("bounty.apply")]
pub fn bounty_tick(_q: Query<(&Transform, &mut BountyMark)>) {}
