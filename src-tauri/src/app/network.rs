//! The saved proxy setting translated into each engine's network config, plus
//! bare curl proxy arguments for the app layer's own curl calls (the theme
//! catalog), so every request honours the same Settings > Network choice.

use std::process::Command;

use crate::app::settings_store::{AppSettings, ProxyMode};
use crate::app::url_guard::validate_custom_proxy;
use crate::errors::AppError;

pub fn validated_custom_proxy(raw: &str, context: &str) -> Result<String, AppError> {
    validate_custom_proxy(raw).map_err(|e| {
        log::warn!("url_guard rejected {context} proxy reason={e}");
        AppError::Engine(e.to_string())
    })
}

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum CodexLaunchProxyCheck {
    Connected { url: String },
    InvalidAddress,
    Unreachable,
}

pub(super) fn explicit_codex_proxy_address(url: &url::Url) -> Option<String> {
    let host = url.host_str().filter(|host| !host.contains([',', ';']))?;
    // URL serialization drops default ports, but curl defaults to 1080 when
    // a proxy URL omits its port.
    let port = url.port_or_known_default().unwrap_or(1080);
    // Resolve through the SOCKS proxy in both curl and the saved environment.
    let scheme = match url.scheme() {
        "socks5" => "socks5h",
        scheme => scheme,
    };
    Some(format!("{scheme}://{host}:{port}"))
}

fn launch_proxy_probe_command(raw: &str) -> Option<(String, Command)> {
    if raw.len() > 2048 {
        return None;
    }
    let url = url::Url::parse(&validate_custom_proxy(raw).ok()?).ok()?;
    if !matches!(url.path(), "" | "/") || url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    let address = explicit_codex_proxy_address(&url)?;
    let mut command = Command::new("/usr/bin/curl");
    command.args([
        "-q",
        "--silent",
        "--head",
        "--max-time",
        "8",
        "--noproxy",
        "",
        "--proxy",
        &address,
        "--output",
        "/dev/null",
        "--write-out",
        "%{http_code}",
        "https://chatgpt.com/robots.txt",
    ]);
    Some((address, command))
}

pub fn check_codex_launch_proxy(raw: &str) -> CodexLaunchProxyCheck {
    use CodexLaunchProxyCheck::{Connected, InvalidAddress, Unreachable};

    let Some((url, mut command)) = launch_proxy_probe_command(raw) else {
        return InvalidAddress;
    };
    let output = command.output();
    if output.is_ok_and(|result| {
        result.status.success()
            && String::from_utf8_lossy(&result.stdout)
                .trim()
                .parse::<u16>()
                .is_ok_and(|status| (200..300).contains(&status))
    }) {
        Connected { url }
    } else {
        Unreachable
    }
}

pub fn mac_network_config(
    settings: &AppSettings,
) -> Result<codex_mac_engine::NetworkConfig, AppError> {
    match settings.proxy_mode {
        ProxyMode::System => Ok(codex_mac_engine::NetworkConfig::system()),
        ProxyMode::Direct => Ok(codex_mac_engine::NetworkConfig::direct()),
        ProxyMode::Custom => {
            let proxy = validated_custom_proxy(&settings.custom_proxy_url, "mac update")?;
            Ok(codex_mac_engine::NetworkConfig::custom(proxy))
        }
    }
}

pub fn win_network_config(
    settings: &AppSettings,
) -> Result<codex_win_engine::NetworkConfig, AppError> {
    match settings.proxy_mode {
        ProxyMode::System => Ok(codex_win_engine::NetworkConfig::system()),
        ProxyMode::Direct => Ok(codex_win_engine::NetworkConfig::direct()),
        ProxyMode::Custom => {
            let proxy = validated_custom_proxy(&settings.custom_proxy_url, "Windows update")?;
            Ok(codex_win_engine::NetworkConfig::custom(proxy))
        }
    }
}

/// curl proxy arguments for the saved setting on this platform.
pub fn curl_proxy_args(settings: &AppSettings) -> Result<Vec<String>, AppError> {
    #[cfg(target_os = "windows")]
    {
        Ok(win_network_config(settings)?.curl_proxy_args())
    }
    #[cfg(not(target_os = "windows"))]
    {
        Ok(mac_network_config(settings)?.curl_proxy_args())
    }
}

#[cfg(test)]
mod tests {
    use super::curl_proxy_args;
    use crate::app::settings_store::{AppSettings, ProxyMode};

    #[test]
    fn launch_proxy_probe_uses_the_same_explicit_endpoint_it_returns_to_save() {
        for (input, expected) in [
            ("http://127.0.0.1:80", "http://127.0.0.1:80"),
            ("http://127.0.0.1", "http://127.0.0.1:80"),
            ("https://proxy.example:443", "https://proxy.example:443"),
            ("socks5://127.0.0.1:7890", "socks5h://127.0.0.1:7890"),
            ("socks5://[::1]", "socks5h://[::1]:1080"),
            ("socks5h://[::1]", "socks5h://[::1]:1080"),
            ("http://127.0.0.1:7890/", "http://127.0.0.1:7890"),
        ] {
            let (saved_address, command) = super::launch_proxy_probe_command(input).unwrap();
            assert_eq!(saved_address, expected);
            assert_eq!(
                command
                    .get_args()
                    .skip_while(|argument| *argument != "--proxy")
                    .nth(1),
                Some(std::ffi::OsStr::new(&saved_address))
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn launch_proxy_check_routes_via_the_selected_proxy_and_rejects_a_failed_tunnel() {
        use super::{check_codex_launch_proxy, CodexLaunchProxyCheck};
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::sync::mpsc;
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (send, receive) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut first_line = String::new();
            BufReader::new(&mut stream)
                .read_line(&mut first_line)
                .unwrap();
            stream
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
            send.send(first_line).unwrap();
        });
        assert_eq!(
            check_codex_launch_proxy(&address),
            CodexLaunchProxyCheck::Unreachable
        );
        assert!(receive
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .starts_with("CONNECT chatgpt.com:443 "));
        assert_eq!(
            check_codex_launch_proxy("http://user:password@localhost:7890"),
            CodexLaunchProxyCheck::InvalidAddress
        );
    }

    fn settings(mode: ProxyMode, custom: &str) -> AppSettings {
        AppSettings {
            proxy_mode: mode,
            custom_proxy_url: custom.to_string(),
            ..AppSettings::default()
        }
    }

    #[test]
    fn direct_mode_disables_every_proxy() {
        assert_eq!(
            curl_proxy_args(&settings(ProxyMode::Direct, "")).unwrap(),
            vec!["--proxy", "", "--noproxy", "*"]
        );
    }

    #[test]
    fn custom_mode_uses_the_validated_proxy() {
        assert_eq!(
            curl_proxy_args(&settings(ProxyMode::Custom, "socks5h://127.0.0.1:7890")).unwrap(),
            vec!["--proxy", "socks5h://127.0.0.1:7890", "--noproxy", ""]
        );
    }

    #[test]
    fn custom_mode_rejects_an_invalid_proxy() {
        assert!(curl_proxy_args(&settings(ProxyMode::Custom, "ftp://proxy")).is_err());
    }
}
