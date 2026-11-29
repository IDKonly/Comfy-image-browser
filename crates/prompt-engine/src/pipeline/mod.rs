//! Workshop batch execution pipeline.

pub mod batch;

pub use batch::{
    run_workshop_batch, LaneCounts, SeparationMode, WorkshopBatchConfig, WorkshopBatchRequest,
    WorkshopBatchResult,
};
