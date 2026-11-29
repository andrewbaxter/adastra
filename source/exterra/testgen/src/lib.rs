#![allow(clippy::all)]

pub mod migrated {
    include!(concat!(env!("OUT_DIR"), "/migrated.rs"));
}

include!(concat!(env!("OUT_DIR"), "/generated.rs"));
