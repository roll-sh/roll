//! roll's one check for outbound connections to addresses a tenant chose ([`roll_net::egress`]), with this cluster's node settings.

pub use roll_net::egress::*;

impl Settings for crate::Cluster {
    fn node_setting(&self, key: &str) -> Option<&str> {
        self.config.node_setting(key)
    }
}
