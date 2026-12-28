use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq, Clone)]
pub enum SovereigntyError {
    #[error("Air-Gap socket lock refused external address {0} (only 127.0.0.1 / ::1 permitted)")]
    AirGapBlocked(String),
    #[error("Private Self-Hosted mode refused non-private or unencrypted endpoint: {0}")]
    PrivateHostBlocked(String),
    #[error(
        "Gateway URL rejected (no embedded credentials, query strings, or fragments allowed): {0}"
    )]
    UnsafeGatewayUrl(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SovereigntyMode {
    #[default]
    LocalAirGap,
    PrivateSelfHosted,
    HybridSplit,
    FrontierLive,
}

impl SovereigntyMode {
    pub fn leaves_computer_badge(self, target_label: Option<&str>) -> String {
        match self {
            Self::LocalAirGap => "Nothing · Loopback Locked (127.0.0.1)".to_string(),
            Self::PrivateSelfHosted => format!(
                "Your Private Host ({})",
                target_label.unwrap_or("Tailscale / LAN GPU")
            ),
            Self::HybridSplit => format!(
                "Scrubbed Text + Masked Crops -> {}",
                target_label.unwrap_or("Cloud Planner")
            ),
            Self::FrontierLive => format!(
                "Live Stream -> {}",
                target_label.unwrap_or("Frontier Realtime")
            ),
        }
    }

    /// Transport-layer IP/socket check executed BEFORE dialing any TCP/UDP/WebRTC socket.
    pub fn verify_socket_addr(self, addr: SocketAddr) -> Result<(), SovereigntyError> {
        let ip = addr.ip();
        match self {
            Self::LocalAirGap => {
                if is_strict_loopback(ip) {
                    Ok(())
                } else {
                    Err(SovereigntyError::AirGapBlocked(addr.to_string()))
                }
            }
            Self::PrivateSelfHosted => {
                if ip.is_loopback() || is_private_or_tailscale(ip) {
                    Ok(())
                } else {
                    Err(SovereigntyError::PrivateHostBlocked(addr.to_string()))
                }
            }
            Self::HybridSplit | Self::FrontierLive => Ok(()),
        }
    }

    pub fn verify_endpoint_url(self, raw_url: &str) -> Result<ParsedEndpoint, SovereigntyError> {
        let parsed = sanitize_gateway_url(raw_url)?;
        match self {
            Self::LocalAirGap => {
                if parsed.loopback_allowed_by(is_strict_loopback) {
                    Ok(parsed)
                } else {
                    Err(SovereigntyError::AirGapBlocked(parsed.origin_key()))
                }
            }
            Self::PrivateSelfHosted => {
                if parsed.is_loopback_host()
                    || parsed.is_private_or_tailscale_host()
                    || parsed.scheme == "https"
                    || parsed.scheme == "wss"
                {
                    Ok(parsed)
                } else {
                    Err(SovereigntyError::PrivateHostBlocked(parsed.origin_key()))
                }
            }
            Self::HybridSplit | Self::FrontierLive => {
                if parsed.is_loopback_host() || parsed.scheme == "https" || parsed.scheme == "wss" {
                    Ok(parsed)
                } else {
                    Err(SovereigntyError::UnsafeGatewayUrl(
                        "Remote cloud endpoints must use https:// or wss://".into(),
                    ))
                }
            }
        }
    }
}

/// Fixed localhost destinations for local HTTP clients. Port zero leaves
/// the explicit URL port or the scheme default in effect.
pub const LOCALHOST_ADDRS: [SocketAddr; 2] = [
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
    SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
];

pub fn is_strict_loopback(ip: IpAddr) -> bool {
    LOCALHOST_ADDRS.iter().any(|addr| addr.ip() == ip)
}

/// Recognizes RFC1918 LAN + Tailscale CGNAT (`100.64.0.0/10`) + IPv6 ULA (`fc00::/7`).
pub fn is_private_or_tailscale(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_private() || (v4.octets()[0] == 100 && (v4.octets()[1] & 0b1100_0000) == 64)
        }
        IpAddr::V6(v6) => (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedEndpoint {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl ParsedEndpoint {
    pub fn origin_key(&self) -> String {
        format!("{}://{}:{}{}", self.scheme, self.host, self.port, self.path)
    }

    pub fn is_loopback_host(&self) -> bool {
        self.loopback_allowed_by(|ip| ip.is_loopback())
    }

    fn loopback_allowed_by(&self, allowed: impl FnOnce(IpAddr) -> bool) -> bool {
        if self.host.eq_ignore_ascii_case("localhost") {
            return true;
        }
        let ip = if let Some(host) = self
            .host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
        {
            host.parse::<Ipv6Addr>().map(IpAddr::V6)
        } else {
            self.host.parse::<Ipv4Addr>().map(IpAddr::V4)
        };
        ip.is_ok_and(allowed)
    }

    pub fn is_private_or_tailscale_host(&self) -> bool {
        let clean = self.host.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = clean.parse::<IpAddr>() {
            return is_private_or_tailscale(ip);
        }
        clean.ends_with(".ts.net") || clean.ends_with(".local")
    }
}

/// Sanitizes custom gateway URLs following OpenSky `SECURITY.md`:
/// - Rejects credentials in URL (`user:pass@`), query strings (`?`), and fragments (`#`).
/// - Normalizes trailing slash so `/v1/` and `/v1` match cleanly.
pub fn sanitize_gateway_url(raw: &str) -> Result<ParsedEndpoint, SovereigntyError> {
    let trimmed = raw.trim();
    if trimmed.contains('?') || trimmed.contains('#') || trimmed.contains('@') {
        return Err(SovereigntyError::UnsafeGatewayUrl(
            "URL must not contain credentials (@), query parameters (?), or fragments (#)".into(),
        ));
    }
    let (scheme_raw, rest) = trimmed
        .split_once("://")
        .ok_or_else(|| SovereigntyError::UnsafeGatewayUrl("missing scheme://".into()))?;
    let scheme = scheme_raw.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "ws" | "wss") {
        return Err(SovereigntyError::UnsafeGatewayUrl(format!(
            "unsupported scheme {scheme}"
        )));
    }
    let (authority, path_raw) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(SovereigntyError::UnsafeGatewayUrl("empty host".into()));
    }
    let (host, port) = if authority.starts_with('[') {
        // IPv6 literal [::1]:8080
        let end_bracket = authority
            .find(']')
            .ok_or_else(|| SovereigntyError::UnsafeGatewayUrl("unclosed IPv6 bracket".into()))?;
        let h = &authority[..=end_bracket];
        let after = &authority[end_bracket + 1..];
        let p = if let Some(p_str) = after.strip_prefix(':') {
            p_str
                .parse::<u16>()
                .map_err(|_| SovereigntyError::UnsafeGatewayUrl("invalid port".into()))?
        } else if after.is_empty() {
            default_port(&scheme)
        } else {
            return Err(SovereigntyError::UnsafeGatewayUrl(
                "invalid IPv6 authority".into(),
            ));
        };
        (h.to_ascii_lowercase(), p)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        let p = p_str
            .parse::<u16>()
            .map_err(|_| SovereigntyError::UnsafeGatewayUrl("invalid port".into()))?;
        (h.to_ascii_lowercase(), p)
    } else {
        (authority.to_ascii_lowercase(), default_port(&scheme))
    };

    let normalized_path = path_raw.trim_end_matches('/').to_string();
    Ok(ParsedEndpoint {
        scheme,
        host,
        port,
        path: normalized_path,
    })
}

fn default_port(scheme: &str) -> u16 {
    match scheme {
        "https" | "wss" => 443,
        _ => 80,
    }
}

/// Custom Gateway Credential Isolation Guard (`saadkamal/opensky` SECURITY.md):
/// Automatically clears any stored bearer token and disables `auto_listen` whenever
/// the gateway's scheme, host, port, or normalized path changes.
#[derive(Debug, Clone, Default)]
pub struct CustomGatewayConfig {
    endpoint: Option<ParsedEndpoint>,
    bearer_token: Option<String>,
    pub auto_listen: bool,
}

impl CustomGatewayConfig {
    pub fn set_url_and_token(
        &mut self,
        url: &str,
        token: Option<String>,
    ) -> Result<(), SovereigntyError> {
        let parsed = sanitize_gateway_url(url)?;
        self.endpoint = Some(parsed);
        self.bearer_token = token;
        Ok(())
    }

    pub fn update_url(&mut self, new_url: &str) -> Result<bool, SovereigntyError> {
        let parsed = sanitize_gateway_url(new_url)?;
        let changed = self.endpoint.as_ref() != Some(&parsed);
        if changed {
            self.bearer_token = None;
            self.auto_listen = false;
        }
        self.endpoint = Some(parsed);
        Ok(changed)
    }

    pub fn bearer_token(&self) -> Option<&str> {
        self.bearer_token.as_deref()
    }

    pub fn endpoint(&self) -> Option<&ParsedEndpoint> {
        self.endpoint.as_ref()
    }
}

pub fn loopback_v4(port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn air_gap_pins_localhost_and_admits_only_its_two_literal_addresses() {
        let local = SovereigntyMode::LocalAirGap;
        assert_eq!(
            LOCALHOST_ADDRS,
            [
                "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
                "[::1]:0".parse::<SocketAddr>().unwrap()
            ]
        );
        for addr in LOCALHOST_ADDRS {
            assert!(local.verify_socket_addr(addr).is_ok());
        }
        for url in [
            "http://localhost:11434",
            "https://LOCALHOST/v1",
            "http://127.0.0.1:8080/v1",
            "http://[::1]:8178",
            "ws://[0:0:0:0:0:0:0:1]/ws",
        ] {
            assert!(local.verify_endpoint_url(url).is_ok(), "{url}");
        }
        for url in [
            "http://127.0.0.2/v1",
            "http://127.255.255.255:11434",
            "http://[::ffff:127.0.0.1]/",
            "http://[::1]extra/",
        ] {
            assert!(local.verify_endpoint_url(url).is_err(), "{url}");
        }
        for addr in [
            "127.0.0.2:8080",
            "127.255.255.255:8080",
            "[::ffff:127.0.0.1]:80",
        ] {
            assert!(local.verify_socket_addr(addr.parse().unwrap()).is_err());
        }
        // A local-only restriction must not change other modes' address rules.
        for mode in [
            SovereigntyMode::PrivateSelfHosted,
            SovereigntyMode::HybridSplit,
            SovereigntyMode::FrontierLive,
        ] {
            assert!(
                mode.verify_socket_addr("127.0.0.2:8080".parse().unwrap())
                    .is_ok()
            );
            assert!(mode.verify_endpoint_url("http://127.0.0.2:8080").is_ok());
        }
    }

    #[test]
    fn air_gap_blocks_external_and_lan_sockets_before_connect() {
        let mode = SovereigntyMode::LocalAirGap;
        assert!(
            mode.verify_socket_addr("127.0.0.1:11434".parse().unwrap())
                .is_ok()
        );
        assert!(
            mode.verify_socket_addr("[::1]:8178".parse().unwrap())
                .is_ok()
        );
        assert!(
            mode.verify_socket_addr("100.88.12.4:18100".parse().unwrap())
                .is_err()
        );
        assert!(
            mode.verify_socket_addr("104.18.32.7:443".parse().unwrap())
                .is_err()
        );
        assert!(
            mode.verify_endpoint_url("http://127.0.0.1:8080/v1/")
                .is_ok()
        );
        assert!(
            mode.verify_endpoint_url("https://api.openai.com/v1")
                .is_err()
        );
    }

    #[test]
    fn private_self_hosted_allows_tailscale_and_switchyard_but_blocks_cleartext_wan() {
        let mode = SovereigntyMode::PrivateSelfHosted;
        assert!(
            mode.verify_socket_addr("100.92.14.9:18100".parse().unwrap())
                .is_ok()
        );
        assert!(
            mode.verify_endpoint_url("http://gpu-host.tail000000.ts.net:18100/v1")
                .is_ok()
        );
        assert!(mode.verify_endpoint_url("http://8.8.8.8:8000/v1").is_err());
    }

    #[test]
    fn changing_gateway_host_port_or_path_wipes_saved_key_and_auto_listen() {
        let mut gw = CustomGatewayConfig {
            auto_listen: true,
            ..Default::default()
        };
        gw.set_url_and_token("http://100.90.1.2:18100/v1", Some("secret-token".into()))
            .unwrap();
        assert_eq!(gw.bearer_token(), Some("secret-token"));

        // Trailing slash makes no difference
        let changed = gw.update_url("http://100.90.1.2:18100/v1/").unwrap();
        assert!(!changed);
        assert_eq!(gw.bearer_token(), Some("secret-token"));
        assert!(gw.auto_listen);

        // Changing host or port wipes token and disables auto_listen
        let changed2 = gw.update_url("http://evil.example.com:18100/v1").unwrap();
        assert!(changed2);
        assert_eq!(gw.bearer_token(), None);
        assert!(!gw.auto_listen);
    }
}
