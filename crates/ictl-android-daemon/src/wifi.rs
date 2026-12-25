//! Android control over Wi-Fi (`adb tcpip`): what is remembered of each phone turned on for it, which network
//! connections count, and which one the agent uses. See the Wi-Fi spec (`docs/superpowers/specs/2026-12-25-android-wifi-tcpip-design.md`).

pub(crate) mod records;
