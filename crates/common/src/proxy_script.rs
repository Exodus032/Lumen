//! Proxy setup scripts (PAC): the network asks, the script engine answers.

use std::sync::Arc;

pub trait ProxyScript: Send + Sync {
    /// What `FindProxyForURL(url, host)` says, e.g. `PROXY a:8080; DIRECT`;
    /// `None`: it failed.
    fn find(&self, url: &str, host: &str) -> Option<String>;
}

/// Makes one from its source.
pub type Compile = fn(source: &str) -> Option<Arc<dyn ProxyScript>>;
