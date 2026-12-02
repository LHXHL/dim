//! Workflow definitions and run records for the native Workflow owner.
//!
//! This crate owns the external definition boundary, the run store and the
//! native declarative owner. Both definition representations decode into one
//! [`Definition`]; the rest of the owner uses that value directly.

pub mod catalog;
pub mod definition;
pub mod document;
pub mod engine;
pub mod owner;
pub mod script;
pub mod session;
pub mod store;

pub use catalog::{Catalog, CatalogError, SaveRequest};
pub use definition::{
    Definition, DefinitionError, Execution, Parameter, Parameters, Policy, Schema, ScriptLanguage,
    Stage as DefinitionStage, Step, Target,
};
pub use document::{DefinitionEntry, DefinitionSource, WorkflowDocument};
pub use owner::{Caller, RunReply, RunRequest, WorkflowError, WorkflowRuns, install};
pub use store::{Run, RunState, RunStore, Stage, StageState, StoreError};
