//! Sandboxed `makepkg` execution via bubblewrap.
//!
//! We delegate all the hard parts — namespace setup, unprivileged bind
//! mounts, capability dropping — to `bwrap`, a well-audited setuid-free
//! sandboxing tool already shipped by Arch. archon's job is just building
//! the right policy and driving `makepkg` through it; we do not reimplement
//! namespace plumbing or package extraction ourselves.
//!
//! The build runs in two stages so network access can be scoped tightly:
//!
//! 1. [`BuildStage::Fetch`] downloads declared sources using a generated
//!    recipe in an isolated workspace. It never evaluates the package recipe.
//! 2. [`BuildStage::Build`] uses `makepkg --holdver` in a private network
//!    namespace. It verifies fetched sources, checks installed dependencies,
//!    and performs extraction, preparation, build and packaging offline.

mod disk;
mod policy;
mod runner;
mod sources;

pub use disk::BuildDiskBudget;
pub use policy::SandboxPolicy;
pub use runner::{BuildStage, SandboxError, SandboxRunner, limit_build_cgroup};
