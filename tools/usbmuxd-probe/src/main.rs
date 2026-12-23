//! usbmuxd-probe: list USB iOS devices and connect to an app port.
//!
//! Transport: macOS `/var/run/usbmuxd` Unix socket; Windows Apple Mobile
//! Device Service on 127.0.0.1:27015. Override with `--tcp <addr>` or
//! `--socket <path>` (unix only) for testing.
//!
//! Wire format: 16-byte little-endian header
//! (length incl. header, version=1, type=8 plist, tag), then XML plist.
//! After a successful Connect result (Number=0) the stream becomes a raw
//! TCP connection to the port the iOS app is listening on.

mod plist;

use plist::Value;
use std::io::{Read, Write};
use std::time::Duration;

const HEADER_LEN: usize = 16;
const PROTO_VERSION: u32 = 1;
const TYPE_PLIST: u32 = 8;

fn frame(tag: u32, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + body.len());
    out.extend_from_slice(&((HEADER_LEN + body.len()) as u32).to_le_bytes());
    out.extend_from_slice(&PROTO_VERSION.to_le_bytes());
    out.extend_from_slice(&TYPE_PLIST.to_le_bytes());
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(body);
    out
}

/// usbmuxd expects PortNumber byte-swapped (network order value stored
/// as a host integer): port 7331 (0x1CA3) is sent as 0xA31C = 41756.
fn usbmuxd_port(port: u16) -> i64 {
    port.swap_bytes() as i64
}

trait Stream: Read + Write {
    fn set_read_timeout(&self, d: Option<Duration>) -> std::io::Result<()>;
}

impl Stream for std::net::TcpStream {
    fn set_read_timeout(&self, d: Option<Duration>) -> std::io::Result<()> {
        std::net::TcpStream::set_read_timeout(self, d)
    }
}

#[cfg(unix)]
impl Stream for std::os::unix::net::UnixStream {
    fn set_read_timeout(&self, d: Option<Duration>) -> std::io::Result<()> {
        std::os::unix::net::UnixStream::set_read_timeout(self, d)
    }
}

fn connect_transport(tcp: Option<&str>, socket: Option<&str>) -> Result<Box<dyn Stream>, String> {
    if let Some(addr) = tcp {
        let s = std::net::TcpStream::connect(addr)
            .map_err(|e| format!("TCP connect to {addr} failed: {e}"))?;
        return Ok(Box::new(s));
    }
    #[cfg(unix)]
    {
        let path = socket.unwrap_or("/var/run/usbmuxd");
        let s = std::os::unix::net::UnixStream::connect(path)
            .map_err(|e| format!("connect to {path} failed: {e} (is usbmuxd running?)"))?;
        return Ok(Box::new(s));
    }
    #[cfg(not(unix))]
    {
        let _ = socket;
        let addr = "127.0.0.1:27015";
        let s = std::net::TcpStream::connect(addr).map_err(|e| {
            format!("TCP connect to {addr} failed: {e} (is Apple Mobile Device Support installed/running?)")
        })?;
        Ok(Box::new(s))
    }
}

fn send_plist(stream: &mut dyn Stream, tag: u32, msg: &Value) -> Result<(), String> {
    let body = plist::encode(msg);
    stream
        .write_all(&frame(tag, &body))
        .map_err(|e| format!("write failed: {e}"))
}

fn recv_plist(stream: &mut dyn Stream) -> Result<Value, String> {
    let mut header = [0u8; HEADER_LEN];
    stream
        .read_exact(&mut header)
        .map_err(|e| format!("read header failed: {e}"))?;
    let length = u32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
    let version = u32::from_le_bytes(header[4..8].try_into().unwrap());
    let mtype = u32::from_le_bytes(header[8..12].try_into().unwrap());
    if length < HEADER_LEN || length > 16 * 1024 * 1024 {
        return Err(format!("implausible message length {length}"));
    }
    if version != PROTO_VERSION || mtype != TYPE_PLIST {
        return Err(format!("unexpected version={version} type={mtype}"));
    }
    let mut body = vec![0u8; length - HEADER_LEN];
    stream
        .read_exact(&mut body)
        .map_err(|e| format!("read body failed: {e}"))?;
    plist::decode(&body)
}

fn list_devices(stream: &mut dyn Stream) -> Result<Vec<Value>, String> {
    let msg = plist::dict(&[
        ("MessageType", Value::String("ListDevices".into())),
        ("ClientVersionString", Value::String("usbmuxd-probe".into())),
        ("ProgName", Value::String("usbmuxd-probe".into())),
    ]);
    send_plist(stream, 1, &msg)?;
    let reply = recv_plist(stream)?;
    match reply.get("DeviceList").and_then(|v| v.as_array()) {
        Some(list) => Ok(list.to_vec()),
        None => Err(format!("reply has no DeviceList: {reply:?}")),
    }
}

fn print_devices(devices: &[Value]) {
    if devices.is_empty() {
        println!("No devices. Plug in iPhone/iPad by USB, unlock it, tap Trust if asked.");
        return;
    }
    for d in devices {
        let id = d.get("DeviceID").and_then(|v| v.as_int()).unwrap_or(-1);
        let props = d.get("Properties");
        let serial = props
            .and_then(|p| p.get("SerialNumber"))
            .and_then(|v| v.as_str())
            .unwrap_or("(unknown)");
        let conn = props
            .and_then(|p| p.get("ConnectionType"))
            .and_then(|v| v.as_str())
            .unwrap_or("(unknown)");
        let product = props
            .and_then(|p| p.get("ProductID"))
            .and_then(|v| v.as_int())
            .unwrap_or(0);
        println!("DeviceID={id}  UDID={serial}  ConnectionType={conn}  ProductID={product:#06x}");
    }
}

/// Connect to `port` on the device; on success the stream is raw TCP to
/// the app. Returns the usbmuxd result number (0 = success).
fn connect_device(stream: &mut dyn Stream, device_id: i64, port: u16) -> Result<i64, String> {
    let msg = plist::dict(&[
        ("MessageType", Value::String("Connect".into())),
        ("DeviceID", Value::Integer(device_id)),
        ("PortNumber", Value::Integer(usbmuxd_port(port))),
        ("ClientVersionString", Value::String("usbmuxd-probe".into())),
        ("ProgName", Value::String("usbmuxd-probe".into())),
    ]);
    send_plist(stream, 2, &msg)?;
    let reply = recv_plist(stream)?;
    let number = reply
        .get("Number")
        .and_then(|v| v.as_int())
        .ok_or_else(|| format!("Connect reply has no Number: {reply:?}"))?;
    Ok(number)
}

fn usage() -> ! {
    eprintln!(
        "usage:\n  usbmuxd-probe [--tcp <addr>] [--socket <path>]            list devices\n  \
         usbmuxd-probe [--tcp <addr>] --connect <device_id> <port> connect to app port\n\
         defaults: macOS /var/run/usbmuxd, Windows 127.0.0.1:27015"
    );
    std::process::exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut tcp: Option<String> = None;
    let mut socket: Option<String> = None;
    let mut connect: Option<(i64, u16)> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--tcp" => {
                i += 1;
                tcp = Some(args.get(i).cloned().unwrap_or_else(|| usage()));
            }
            "--socket" => {
                i += 1;
                socket = Some(args.get(i).cloned().unwrap_or_else(|| usage()));
            }
            "--connect" => {
                let id: i64 = args
                    .get(i + 1)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_else(|| usage());
                let port: u16 = args
                    .get(i + 2)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_else(|| usage());
                connect = Some((id, port));
                i += 2;
            }
            "-h" | "--help" => usage(),
            _ => usage(),
        }
        i += 1;
    }

    let mut stream = match connect_transport(tcp.as_deref(), socket.as_deref()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));

    match connect {
        None => match list_devices(&mut *stream) {
            Ok(devices) => print_devices(&devices),
            Err(e) => {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        },
        Some((device_id, port)) => match connect_device(&mut *stream, device_id, port) {
            Ok(0) => {
                println!(
                    "Connect OK: raw stream to device {device_id} port {port}. \
                     Reading up to 4 KiB (3s timeout)…"
                );
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let mut buf = [0u8; 4096];
                match stream.read(&mut buf) {
                    Ok(0) => println!("(peer closed, no bytes)"),
                    Ok(n) => {
                        println!("received {n} bytes:");
                        println!("{}", String::from_utf8_lossy(&buf[..n]));
                    }
                    Err(e) => println!("(no bytes within timeout: {e})"),
                }
            }
            Ok(number) => {
                eprintln!(
                    "Connect failed: usbmuxd result Number={number} \
                     (common: 2 = connection refused — app not listening on port {port}?; \
                     3 = device not found / not paired)"
                );
                std::process::exit(1);
            }
            Err(e) => {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_framing() {
        let body = b"<plist/>";
        let f = frame(9, body);
        assert_eq!(f.len(), HEADER_LEN + body.len());
        assert_eq!(u32::from_le_bytes(f[0..4].try_into().unwrap()), 24);
        assert_eq!(u32::from_le_bytes(f[4..8].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(f[8..12].try_into().unwrap()), 8);
        assert_eq!(u32::from_le_bytes(f[12..16].try_into().unwrap()), 9);
        assert_eq!(&f[16..], body);
    }

    #[test]
    fn port_byte_swap() {
        // 7331 = 0x1CA3 → sent as 0xA31C = 41756.
        assert_eq!(usbmuxd_port(7331), 41756);
        assert_eq!(usbmuxd_port(62078), 62078u16.swap_bytes() as i64);
    }

    #[test]
    fn list_devices_message_shape() {
        let msg = plist::dict(&[("MessageType", Value::String("ListDevices".into()))]);
        let xml = String::from_utf8(plist::encode(&msg)).unwrap();
        assert!(xml.contains("<key>MessageType</key><string>ListDevices</string>"));
    }
}
