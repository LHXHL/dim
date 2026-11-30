//! Workflow definitions and run records for the native Workflow owner.
//!
//! This crate owns the external definition boundary. Both source
//! representations decode into one [`Definition`]; the rest of the owner uses
//! that value directly. It does not read files, launch Sessions or execute
//! scripts.

pub mod definition;

pub use definition::{
    Definition, DefinitionError, Execution, Parameter, Parameters, Policy, Schema, ScriptLanguage,
    Stage, Step, Target,
};
