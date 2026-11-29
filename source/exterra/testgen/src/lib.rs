#![allow(clippy::all)]

pub mod migrated {
    include!(concat!(env!("OUT_DIR"), "/migrated.rs"));
}

exterra_adastra::import!(pub fake);
