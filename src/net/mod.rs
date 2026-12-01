//! Getting things from the internet: plain downloads, and HTTP that falls
//! back to the embedded dpi-proxy when a network blocks Steam.

pub mod download;
pub mod fetch;
#[cfg(test)]
pub mod testing;
