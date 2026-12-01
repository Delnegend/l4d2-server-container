//! Everything about map files, with no Discord in it: what is installed,
//! how to install one, what is inside a VPK, the readable names, and Steam
//! Workshop lookups.

pub mod install;
pub mod installed;
pub mod names;
#[cfg(test)]
pub mod testing;
pub mod vpk;
pub mod workshop;
