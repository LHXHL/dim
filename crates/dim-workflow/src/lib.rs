//! Workflow definitions and run records for the native Workflow owner.
//!
//! This crate owns the external definition boundary. Both source
//! representations decode into one [`Definition`]; the rest of the owner uses
//! that value directly. It does not read files, launch Sessions or execute
//! scripts.

pub mod catalog;
pub mod definition;
pub mod document;
pub mod store;

pub use catalog::{Catalog, CatalogError, SaveRequest};
pub use definition::{
    Definition, DefinitionError, Execution, Parameter, Parameters, Policy, Schema, ScriptLanguage,
    Stage as DefinitionStage, Step, Target,
};
pub use document::{DefinitionEntry, DefinitionSource, WorkflowDocument};
pub use store::{Run, RunState, RunStore, Stage, StageState, StoreError};
