#![allow(clippy::all)]

pub mod migrated {
    include!(concat!(env!("OUT_DIR"), "/migrated.rs"));
}

adastra_exterra::import!(pub fake);
