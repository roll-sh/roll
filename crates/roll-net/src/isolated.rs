//! A Docker network with no address of the host's on it: `--internal`, with the isolated gateway
//! Docker has from version 28. No I/O, as in [`crate::subnets`]: each product makes the network
//! with [`OPTIONS`], asks its own docker runner [`VERSION`] and [`inspect`], and [`judge`] says
//! whether it's one. That holds for a network that was there already, too.

const V4: &str = "com.docker.network.bridge.gateway_mode_ipv4";
const V6: &str = "com.docker.network.bridge.gateway_mode_ipv6";

/// What `docker network create` is asked with, besides `--internal`.
pub const OPTIONS: [&str; 4] = ["-o", "com.docker.network.bridge.gateway_mode_ipv4=isolated", "-o", "com.docker.network.bridge.gateway_mode_ipv6=isolated"];

/// The first Docker that has it.
const SINCE: u32 = 28;

/// Asks the server's version (never the client's).
pub const VERSION: [&str; 3] = ["version", "-f", "{{.Server.Version}}"];

/// Asks what `network` is.
pub fn inspect(network: &str) -> [&str; 5] {
    ["network", "inspect", "-f", "{\"internal\":{{json .Internal}},\"options\":{{json .Options}},\"ipam\":{{json .IPAM.Config}}}", network]
}

/// Whether a server of `version` can make one: why not, else.
pub fn server(version: &str) -> Result<(), String> {
    let version = version.trim();
    match version.split('.').next().and_then(|major| major.parse::<u32>().ok()) {
        Some(major) if major >= SINCE => Ok(()),
        Some(_) => Err(format!("Docker {SINCE} or later is needed for a network with an isolated gateway, and this server is {version}")),
        None => Err(format!("Docker {SINCE} or later is needed for a network with an isolated gateway, and this server's version can't be read ({version:?})")),
    }
}

/// Whether the network `inspected` tells of has no address of the host's on it, on a server of
/// `version`: why not, else. All of it has to be there: the options are given back as they were
/// asked for, and a network made before an upgrade keeps the gateway it had.
pub fn judge(version: &str, inspected: &str) -> Result<(), String> {
    server(version)?;
    let n: serde_json::Value = serde_json::from_str(inspected.trim()).map_err(|_| "Docker's answer about the network can't be read".to_string())?;
    if n["internal"] != true {
        return Err("the network isn't internal".into());
    }
    if [V4, V6].iter().any(|o| n["options"][o] != "isolated") {
        return Err("the network wasn't made with an isolated gateway".into());
    }
    let Some(ipam) = n["ipam"].as_array() else { return Err("Docker didn't say which addresses the network has".into()) };
    let gateways: Vec<&str> = ipam.iter().filter_map(|c| c["Gateway"].as_str()).filter(|g| !g.is_empty()).collect();
    if !gateways.is_empty() {
        return Err(format!("the network has a gateway ({}), as one made before Docker {SINCE} keeps", gateways.join(", ")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Docker's own answers, as 28.0.4, 28.5.2 and 29.4.2 give them.
    #[test]
    fn a_network_is_isolated_only_where_all_of_it_is_there() {
        let made = r#"{"internal":true,"options":{"com.docker.network.bridge.gateway_mode_ipv4":"isolated","com.docker.network.bridge.gateway_mode_ipv6":"isolated"},"ipam":[{"Subnet":"10.253.12.64/26"}]}"#;
        for version in ["28.0.4", "28.5.2\n", "29.4.2", "30.0.0-rc.1"] {
            assert_eq!(judge(version, made), Ok(()), "{version}");
        }
        for version in ["26.1.4", "27.5.1", "5.2.1", "", "dev", "v28"] {
            assert!(judge(version, made).unwrap_err().contains("Docker 28 or later is needed"), "{version}");
        }
        // Made before an upgrade, plain `--internal`, not internal, one family only, and
        // answers that don't say.
        let not = [
            made.replace(r#""Subnet":"10.253.12.64/26""#, r#""Subnet":"10.253.12.64/26","Gateway":"10.253.12.65""#),
            r#"{"internal":true,"options":{},"ipam":[{"Subnet":"10.253.13.64/26"}]}"#.into(),
            made.replace("\"internal\":true", "\"internal\":false"),
            made.replace("ipv6\":\"isolated", "ipv6\":\"nat"),
            made.replace(r#"[{"Subnet":"10.253.12.64/26"}]"#, "null"),
            r#"{"internal":true,"options":null,"ipam":[]}"#.into(),
            String::new(),
        ];
        for said in not {
            assert!(judge("28.5.2", &said).is_err(), "{said}");
        }
    }
}
