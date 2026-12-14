#[doc(hidden)]
pub mod __private {
    pub use {
        crate::inline::inline_node,
        serde,
        serde_json,
    };
}
#[cfg(feature = "app")]
pub mod app;
pub mod apply;
pub mod error;
pub mod expand;
pub mod fixup;
#[cfg(feature = "gcs")]
pub mod gcs;
pub mod graph;
mod inline;
pub mod node;
pub mod observe;
pub mod refs;
pub mod render;
pub mod resource;
#[cfg(feature = "s3")]
pub mod s3;
pub mod sanitize;
pub mod state;
pub mod store;
pub mod typed;
pub mod value;

pub use {
    adastra_macros::{
        inline,
        record,
        resource,
    },
    apply::{
        Action,
        Change,
        Checkpoint,
        Closure,
        DiffReport,
        Options,
        Outcome,
        RefreshReport,
        Report,
        Scope,
        apply,
        apply_with,
        diff,
        diff_with,
        refresh,
        refresh_with,
    },
    error::{
        ApplyError,
        Op,
        OpError,
    },
    expand::Expand,
    fixup::{
        import,
        import_with,
    },
    graph::Graph,
    node::{
        ChangePolicy,
        Edge,
        EventRef,
        FieldOverride,
        NodeDef,
        NodeId,
        TypeId,
    },
    observe::{
        Collect,
        Event,
        Intent,
        Log,
    },
    refs::{
        ListRef,
        MapRef,
        RefBase,
        Referable,
        Refs,
    },
    resource::{
        Created,
        InputAttrs,
        InstanceView,
        Observed,
        OpContext,
        OutputAttrs,
        Register,
        Registry,
        ResourceType,
        Schema,
        Shape,
    },
    sanitize::sanitize,
    state::{
        Expanded,
        Instance,
        InstanceId,
        InstanceRef,
        NodeState,
        Redaction,
        STATE_VERSION,
        State,
    },
    store::{
        Revision,
        StateStore,
        StoreError,
    },
    typed::{
        Empty,
        Resource,
        TypedCreated,
        TypedInstance,
        TypedObserved,
    },
    value::{
        Expr,
        Field,
        Hash,
        Json,
        PatSeg,
        Path,
        Pattern,
        Record,
        Reference,
        Seg,
        Target,
        Value,
    },
};
