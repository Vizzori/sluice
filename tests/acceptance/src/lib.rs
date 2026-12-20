//! The black-box acceptance suite of sluice. It starts the built `sluice` binary as every part
//! of a deployment, talks to it only through the contract in FEAT-0's `openapi.yaml` (and the
//! test seams `docs/design/test-seams.md` names), and runs the Gherkin loam generates from
//! FEAT-0's sluice requirements.

#![expect(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "a step that panics has failed, which is what it is for"
)]

pub mod answer;
pub mod deployment;
pub mod expected;
pub mod mock;
pub mod pki;
pub mod prices;
pub mod scope;
pub mod steps;
pub mod store;
pub mod world;

pub use world::SluiceWorld;
