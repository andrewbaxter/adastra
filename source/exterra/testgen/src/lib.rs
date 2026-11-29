#![allow(clippy::all)]

include!(concat!(env!("OUT_DIR"), "/generated.rs"));

pub mod migrated {
    include!(concat!(env!("OUT_DIR"), "/migrated.rs"));
}
