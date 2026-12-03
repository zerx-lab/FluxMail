// Marks the whole file as test code, so clippy's test allowances
// (clippy.toml) also cover helpers that are not `#[test]` functions.
#![cfg(test)]

mod discovery;
mod openpgp;
mod ring;
mod smime;
mod trust;
