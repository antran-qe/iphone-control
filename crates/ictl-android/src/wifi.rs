//! What adb over Wi-Fi needs to know without asking adb: where to find the phone's address, the
//! port to restart adbd on, and which adb serials are network connections.
//!
//! See the Wi-Fi design spec.

use std::net::{IpAddr, Ipv4Addr};

/// The port `adb tcpip` restarts adbd on, the one adb itself uses by default.
pub const WIFI_PORT: u16 = 5555;

/// The shell command whose output [`parse_ipv4`] reads: the phone's address on its Wi-Fi interface.
pub const IP_CMD: &str = "ip -f inet addr show wlan0";

/// The system property adbd keeps its TCP port in (empty or `0` while it listens on USB only).
pub const TCP_PORT_PROP: &str = "service.adb.tcp.port";

/// The first `inet A.B.C.D/NN` of `ip_output` that is not a loopback (`127.*`) address.
pub fn parse_ipv4(ip_output: &str) -> Option<Ipv4Addr> {
    ip_output.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        if words.next()? != "inet" {
            return None;
        }
        let ip: Ipv4Addr = words.next()?.split('/').next()?.parse().ok()?;
        (!ip.is_loopback()).then_some(ip)
    })
}

/// `ip` as adb names it on the network: `<ip>:5555`.
pub fn address(ip: Ipv4Addr) -> String {
    format!("{ip}:{WIFI_PORT}")
}

/// Whether adb's `serial` is a network connection (`host:port`, the host an IP address or a
/// hostname) rather than a USB serial, an emulator (`emulator-5554`) or a paired device's TLS
/// service name.
pub fn is_network_serial(serial: &str) -> bool {
    if is_paired_tls(serial) {
        return false;
    }
    let Some((host, port)) = serial.rsplit_once(':') else {
        return false;
    };
    if port.parse::<u16>().is_err() {
        return false;
    }
    match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(v6) => v6.parse::<std::net::Ipv6Addr>().is_ok(),
        None => host.parse::<IpAddr>().is_ok() || is_hostname(host),
    }
}

/// Whether `serial` is the service name of a device paired over wireless debugging
/// (`adb-<serial>-<suffix>._adb-tls-connect._tcp`).
pub fn is_paired_tls(serial: &str) -> bool {
    serial.contains("._adb-tls-")
}

/// A DNS name: dot-separated labels of letters, digits and hyphens, none empty or edged by a hyphen.
fn is_hostname(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ipv4_reads_the_wlan_address() {
        let out = "30: wlan0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500\n    inet 192.0.2.10/24 brd 192.0.2.255 scope global wlan0\n";
        assert_eq!(parse_ipv4(out), Some(Ipv4Addr::new(192, 0, 2, 10)));
    }

    #[test]
    fn parse_ipv4_is_none_without_an_address() {
        assert_eq!(parse_ipv4("Device \"wlan0\" does not exist.\n"), None);
        assert_eq!(parse_ipv4(""), None);
    }

    #[test]
    fn parse_ipv4_skips_loopback() {
        let out = "    inet 127.0.0.1/8 scope host lo\n    inet 192.0.2.10/24 brd 192.0.2.255 scope global wlan0\n";
        assert_eq!(parse_ipv4(out), Some(Ipv4Addr::new(192, 0, 2, 10)));
    }

    #[test]
    fn address_appends_the_wifi_port() {
        assert_eq!(address(Ipv4Addr::new(192, 0, 2, 10)), "192.0.2.10:5555");
    }

    #[test]
    fn network_serials_are_told_apart() {
        assert!(is_network_serial("192.0.2.10:5555"));
        assert!(is_network_serial("[2001:db8::1]:5555"));
        assert!(is_network_serial("pixel.local:5555"));
        assert!(!is_network_serial("0A1B2C3D4E5F"));
        assert!(!is_network_serial("emulator-5554"));
        assert!(!is_network_serial("192.0.2.10:notaport"));
        let tls = "adb-0A1B2C3D4E5F-abc._adb-tls-connect._tcp";
        assert!(!is_network_serial(tls));
        assert!(is_paired_tls(tls));
        assert!(!is_paired_tls("192.0.2.10:5555"));
        assert!(!is_paired_tls("0A1B2C3D4E5F"));
    }
}
