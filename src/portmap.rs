//! Asking the home router to forward a port to this PC, so paired devices elsewhere can reach
//! it: UPnP IGD (most home routers) or NAT-PMP. Everything here only talks to the router on the
//! local network, and nothing here is used unless "Reachable over the internet" is on.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows::Win32::Networking::WinSock::{IP_MULTICAST_IF, IPPROTO_IP, SOCKET, setsockopt};

use crate::util::{R, err};
use crate::win;

/// How a mapping was made, and what is needed to renew or remove it.
#[derive(Clone, Debug, PartialEq)]
pub enum Via {
    Upnp { control: String, service: String, internal: Ipv4Addr },
    NatPmp { gateway: Ipv4Addr },
}

impl Via {
    pub fn name(&self) -> &'static str {
        match self {
            Via::Upnp { .. } => "UPnP",
            Via::NatPmp { .. } => "NAT-PMP",
        }
    }
}

/// A router that answered.
#[derive(Clone, Debug, PartialEq)]
pub struct Router {
    pub via: Via,
    /// The router's own internet address, if it told us.
    pub external_ip: Option<Ipv4Addr>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mapping {
    pub external_ip: Ipv4Addr,
    pub external_port: u16,
    pub internal_port: u16,
    /// 0 = until the router restarts (some routers only offer that).
    pub lease_secs: u32,
    pub via: Via,
}

/// Find the router (UPnP and NAT-PMP are asked at the same time; UPnP wins if both answer).
pub fn discover() -> Option<Router> {
    let (tx, rx) = mpsc::channel();
    let tx2 = tx.clone();
    crate::net::spawn("upnp-find", move || {
        let _ = tx.send(upnp_discover());
    });
    crate::net::spawn("natpmp-find", move || {
        let _ = tx2.send(natpmp_discover());
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut natpmp = None;
    for _ in 0..2 {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(Some(r @ Router { via: Via::Upnp { .. }, .. })) => return Some(r),
            Ok(Some(r)) => natpmp = Some(r),
            Ok(None) => {}
            Err(_) => break,
        }
    }
    natpmp
}

/// Forward `external_port` on the router to `internal_port` on this PC (TCP).
pub fn map(router: &Router, internal_port: u16, external_port: u16, lease_secs: u32) -> R<Mapping> {
    match &router.via {
        Via::Upnp { control, service, internal } => {
            let ext_ip = match router.external_ip {
                Some(ip) => ip,
                None => upnp_external_ip(control, service)?,
            };
            let mut lease = lease_secs;
            let mut ext = external_port;
            for _ in 0..3 {
                match upnp_add(control, service, *internal, internal_port, ext, lease) {
                    Ok(()) => {
                        return Ok(Mapping { external_ip: ext_ip, external_port: ext, internal_port, lease_secs: lease, via: router.via.clone() });
                    }
                    Err(UpnpError::Code(725)) => lease = 0, // only permanent leases supported
                    Err(UpnpError::Code(724)) => ext = internal_port, // external and internal port must match
                    Err(UpnpError::Code(718)) => return Err("that port is already forwarded to another device".into()),
                    Err(e) => return Err(e.to_string()),
                }
            }
            Err("the router refused the port mapping".into())
        }
        Via::NatPmp { gateway } => {
            let ext_ip = match router.external_ip {
                Some(ip) => ip,
                None => natpmp_external_ip(*gateway)?,
            };
            let lease = if lease_secs == 0 { 7200 } else { lease_secs };
            let (ext, granted) = natpmp_map(*gateway, internal_port, external_port, lease)?;
            Ok(Mapping { external_ip: ext_ip, external_port: ext, internal_port, lease_secs: granted, via: router.via.clone() })
        }
    }
}

/// Remove a mapping again (best effort).
pub fn unmap(m: &Mapping) {
    match &m.via {
        Via::Upnp { control, service, .. } => {
            let args = [("NewRemoteHost", String::new()), ("NewExternalPort", m.external_port.to_string()), ("NewProtocol", "TCP".into())];
            let _ = soap(control, service, "DeletePortMapping", &args);
        }
        Via::NatPmp { gateway } => {
            let _ = natpmp_map(*gateway, m.internal_port, 0, 0);
        }
    }
}

// ---------- UPnP IGD ----------

const SSDP: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);
const SEARCH_TARGETS: [&str; 4] = [
    "urn:schemas-upnp-org:device:InternetGatewayDevice:1",
    "urn:schemas-upnp-org:device:InternetGatewayDevice:2",
    "urn:schemas-upnp-org:service:WANIPConnection:1",
    "urn:schemas-upnp-org:service:WANPPPConnection:1",
];

fn upnp_discover() -> Option<Router> {
    for loc in ssdp_search(Duration::from_millis(1500)) {
        let Ok((status, body)) = http("GET", &loc, &[], "") else { continue };
        if status != 200 {
            continue;
        }
        let Some((service, control)) = find_wan_service(&body, &loc) else { continue };
        let Some((host, _)) = parse_url(&control) else { continue };
        if !crate::net::is_local_ip(&host.ip()) {
            continue; // a router lives on the local network; don't post anywhere else
        }
        let Some(internal) = local_ip_towards(host) else { continue };
        let external_ip = upnp_external_ip(&control, &service).ok();
        return Some(Router { via: Via::Upnp { control, service, internal }, external_ip });
    }
    None
}

/// M-SEARCH on every IPv4 interface and straight at every default gateway. Returns the
/// description URLs of devices that answered (only those served from the answering address).
fn ssdp_search(wait: Duration) -> Vec<String> {
    let ifaces = win::local_addrs().v4;
    let mut socks = Vec::new();
    for i in &ifaces {
        let Ok(s) = UdpSocket::bind((i.ip, 0)) else { continue };
        let _ = s.set_multicast_ttl_v4(2);
        let addr = u32::from(i.ip).to_be_bytes();
        unsafe {
            let _ = setsockopt(SOCKET(s.as_raw_socket() as usize), IPPROTO_IP.0, IP_MULTICAST_IF, Some(&addr));
        }
        for st in SEARCH_TARGETS {
            let msg = format!("M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: {st}\r\n\r\n");
            let _ = s.send_to(msg.as_bytes(), SSDP);
            if let Some(gw) = i.gateway {
                let _ = s.send_to(msg.as_bytes(), (gw, 1900));
            }
        }
        socks.push(s);
    }
    if socks.is_empty() {
        return Vec::new();
    }
    let deadline = Instant::now() + wait;
    let mut found: Vec<String> = Vec::new();
    let mut buf = [0u8; 2048];
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let step = left.min(Duration::from_millis(50)).max(Duration::from_millis(1));
        for s in &socks {
            let _ = s.set_read_timeout(Some(step / socks.len().max(1) as u32 + Duration::from_millis(1)));
            if let Ok((n, src)) = s.recv_from(&mut buf) {
                let text = String::from_utf8_lossy(&buf[..n]);
                if let Some(loc) = header(&text, "location")
                    && parse_url(&loc).is_some_and(|(a, _)| a.ip() == src.ip())
                    && !found.contains(&loc)
                {
                    found.push(loc);
                }
            }
        }
        if !found.is_empty() && deadline.saturating_duration_since(Instant::now()) < wait / 2 {
            break; // answers arrive together; no need to wait for stragglers
        }
    }
    found
}

fn header(resp: &str, name: &str) -> Option<String> {
    resp.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string())
    })
}

/// "http://192.168.1.1:5000/rootDesc.xml" -> (192.168.1.1:5000, "/rootDesc.xml"). IP literals only.
fn parse_url(u: &str) -> Option<(SocketAddr, String)> {
    let rest = u.strip_prefix("http://")?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, "/".to_string()),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().ok()?),
        None => (hostport, 80),
    };
    let ip: Ipv4Addr = host.parse().ok()?;
    Some((SocketAddr::from((ip, port)), path))
}

fn tag<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let s = xml.find(&open)? + open.len();
    let e = xml[s..].find(&close)? + s;
    Some(xml[s..e].trim())
}

/// The WAN connection service in a device description: (service type, absolute control URL).
fn find_wan_service(xml: &str, location: &str) -> Option<(String, String)> {
    let mut best: Option<(usize, String, String)> = None;
    for block in xml.split("<service>").skip(1) {
        let block = block.split("</service>").next().unwrap_or(block);
        let (Some(st), Some(ctl)) = (tag(block, "serviceType"), tag(block, "controlURL")) else { continue };
        let rank = if st.starts_with("urn:schemas-upnp-org:service:WANIPConnection:2") {
            0
        } else if st.starts_with("urn:schemas-upnp-org:service:WANIPConnection:1") {
            1
        } else if st.starts_with("urn:schemas-upnp-org:service:WANPPPConnection:1") {
            2
        } else {
            continue;
        };
        if best.as_ref().is_none_or(|b| rank < b.0) {
            best = Some((rank, st.to_string(), ctl.to_string()));
        }
    }
    let (_, st, ctl) = best?;
    let control = if ctl.starts_with("http://") {
        ctl
    } else {
        let base = tag(xml, "URLBase").filter(|b| b.starts_with("http://")).map(str::to_string).unwrap_or_else(|| {
            let (addr, _) = parse_url(location).expect("checked by the caller");
            format!("http://{addr}")
        });
        format!("{}/{}", base.trim_end_matches('/'), ctl.trim_start_matches('/'))
    };
    Some((st, control))
}

/// The local address this PC uses to reach `to` (picks the right interface on multi-homed PCs).
fn local_ip_towards(to: SocketAddr) -> Option<Ipv4Addr> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    s.connect(to).ok()?;
    match s.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

/// Tiny HTTP/1.1 client for the router's description and control URLs. Returns (status, body).
fn http(method: &str, url: &str, headers: &[(&str, String)], body: &str) -> R<(u16, String)> {
    let (addr, path) = parse_url(url).ok_or("bad router URL")?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(err)?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(4)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(4)));
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nUser-Agent: EdgeDrop\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() || method == "POST" {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    req.push_str("\r\n");
    req.push_str(body);
    s.write_all(req.as_bytes()).map_err(err)?;
    let mut raw = Vec::new();
    let _ = s.take(512 * 1024).read_to_end(&mut raw);
    parse_http_response(&raw)
}

fn parse_http_response(raw: &[u8]) -> R<(u16, String)> {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text.split_once("\r\n\r\n").ok_or("incomplete answer from the router")?;
    let status = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).ok_or("bad answer from the router")?;
    let chunked = header(head, "transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    let body = if chunked { dechunk(body) } else { body.to_string() };
    Ok((status, body))
}

fn dechunk(mut s: &str) -> String {
    let mut out = String::new();
    while let Some((size, rest)) = s.split_once("\r\n") {
        let Ok(n) = usize::from_str_radix(size.split(';').next().unwrap_or("").trim(), 16) else { break };
        if n == 0 || rest.len() < n {
            out.push_str(&rest[..rest.len().min(n)]);
            break;
        }
        out.push_str(&rest[..n]);
        s = rest[n..].trim_start_matches("\r\n");
    }
    out
}

#[derive(Debug)]
enum UpnpError {
    Code(u32),
    Other(String),
}

impl std::fmt::Display for UpnpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UpnpError::Code(c) => write!(f, "the router refused (UPnP error {c})"),
            UpnpError::Other(s) => f.write_str(s),
        }
    }
}

fn soap(control: &str, service: &str, action: &str, args: &[(&str, String)]) -> Result<String, UpnpError> {
    let mut inner = String::new();
    for (k, v) in args {
        inner.push_str(&format!("<{k}>{v}</{k}>"));
    }
    let body = format!(
        "<?xml version=\"1.0\"?>\r\n<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body><u:{action} xmlns:u=\"{service}\">{inner}</u:{action}></s:Body></s:Envelope>\r\n"
    );
    let headers = [("Content-Type", "text/xml; charset=\"utf-8\"".to_string()), ("SOAPAction", format!("\"{service}#{action}\""))];
    let (status, resp) = http("POST", control, &headers, &body).map_err(UpnpError::Other)?;
    if status == 200 {
        return Ok(resp);
    }
    match tag(&resp, "errorCode").and_then(|c| c.parse().ok()) {
        Some(code) => Err(UpnpError::Code(code)),
        None => Err(UpnpError::Other(format!("the router answered HTTP {status}"))),
    }
}

fn upnp_external_ip(control: &str, service: &str) -> R<Ipv4Addr> {
    let resp = soap(control, service, "GetExternalIPAddress", &[]).map_err(|e| e.to_string())?;
    tag(&resp, "NewExternalIPAddress").and_then(|s| s.parse().ok()).ok_or_else(|| "the router doesn't know its internet address".into())
}

fn upnp_add(control: &str, service: &str, internal: Ipv4Addr, internal_port: u16, external_port: u16, lease: u32) -> Result<(), UpnpError> {
    let args = [
        ("NewRemoteHost", String::new()),
        ("NewExternalPort", external_port.to_string()),
        ("NewProtocol", "TCP".to_string()),
        ("NewInternalPort", internal_port.to_string()),
        ("NewInternalClient", internal.to_string()),
        ("NewEnabled", "1".to_string()),
        ("NewPortMappingDescription", "EdgeDrop".to_string()),
        ("NewLeaseDuration", lease.to_string()),
    ];
    soap(control, service, "AddPortMapping", &args).map(|_| ())
}

// ---------- NAT-PMP (RFC 6886) ----------

fn natpmp_request(gateway: Ipv4Addr, req: &[u8], want_len: usize) -> R<Vec<u8>> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(err)?;
    s.connect((gateway, 5351)).map_err(err)?;
    let mut buf = [0u8; 64];
    for wait_ms in [250u64, 500, 1000] {
        s.send(req).map_err(err)?;
        let until = Instant::now() + Duration::from_millis(wait_ms);
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            let _ = s.set_read_timeout(Some(left.max(Duration::from_millis(1))));
            match s.recv(&mut buf) {
                Ok(n) if n >= want_len && buf[0] == 0 && buf[1] == req[1] + 128 => {
                    let code = u16::from_be_bytes([buf[2], buf[3]]);
                    if code != 0 {
                        return Err(format!("the router refused (NAT-PMP result {code})"));
                    }
                    return Ok(buf[..n].to_vec());
                }
                Ok(_) => continue,
                Err(_) => break,
            }
        }
    }
    Err("no NAT-PMP answer".into())
}

fn natpmp_external_ip(gateway: Ipv4Addr) -> R<Ipv4Addr> {
    let r = natpmp_request(gateway, &[0, 0], 12)?;
    Ok(Ipv4Addr::new(r[8], r[9], r[10], r[11]))
}

/// Returns (external port the router picked, lease it granted).
fn natpmp_map(gateway: Ipv4Addr, internal: u16, external: u16, lease: u32) -> R<(u16, u32)> {
    let mut req = vec![0u8, 2, 0, 0];
    req.extend_from_slice(&internal.to_be_bytes());
    req.extend_from_slice(&external.to_be_bytes());
    req.extend_from_slice(&lease.to_be_bytes());
    let r = natpmp_request(gateway, &req, 16)?;
    Ok((u16::from_be_bytes([r[10], r[11]]), u32::from_be_bytes([r[12], r[13], r[14], r[15]])))
}

fn natpmp_discover() -> Option<Router> {
    let gateways: Vec<Ipv4Addr> = win::local_addrs().v4.iter().filter_map(|i| i.gateway).collect();
    for gw in gateways {
        if let Ok(ip) = natpmp_external_ip(gw) {
            return Some(Router { via: Via::NatPmp { gateway: gw }, external_ip: Some(ip) });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const DESC: &str = r#"<?xml version="1.0"?><root><device><deviceList><device><serviceList>
        <service><serviceType>urn:schemas-upnp-org:service:WANCommonInterfaceConfig:1</serviceType><controlURL>/ctl/CmnIfCfg</controlURL></service>
        <service><serviceType>urn:schemas-upnp-org:service:WANPPPConnection:1</serviceType><controlURL>/ctl/PPP</controlURL></service>
        <service><serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType><controlURL>/ctl/IPConn</controlURL></service>
        </serviceList></device></deviceList></device></root>"#;

    #[test]
    fn picks_the_ip_connection_service_and_resolves_its_url() {
        let (st, ctl) = find_wan_service(DESC, "http://192.168.1.1:5000/rootDesc.xml").unwrap();
        assert_eq!(st, "urn:schemas-upnp-org:service:WANIPConnection:1");
        assert_eq!(ctl, "http://192.168.1.1:5000/ctl/IPConn");
        let with_base = DESC.replace("<root>", "<root><URLBase>http://10.0.0.1:49152/</URLBase>");
        assert_eq!(find_wan_service(&with_base, "http://10.0.0.1:1/x").unwrap().1, "http://10.0.0.1:49152/ctl/IPConn");
        assert!(find_wan_service("<root/>", "http://10.0.0.1/").is_none());
    }

    #[test]
    fn urls_headers_and_chunked_bodies() {
        assert_eq!(parse_url("http://192.168.0.1/desc.xml"), Some(("192.168.0.1:80".parse().unwrap(), "/desc.xml".into())));
        assert_eq!(parse_url("http://192.168.0.1:1900"), Some(("192.168.0.1:1900".parse().unwrap(), "/".into())));
        assert!(parse_url("http://router.local/x").is_none(), "names are not followed");
        assert!(parse_url("https://192.168.0.1/").is_none());
        let ssdp = "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=120\r\nLocation: http://192.168.0.1:5000/rootDesc.xml\r\n\r\n";
        assert_eq!(header(ssdp, "LOCATION").as_deref(), Some("http://192.168.0.1:5000/rootDesc.xml"));
        let resp = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        assert_eq!(parse_http_response(resp).unwrap(), (200, "hello world".into()));
    }

    /// A fake router on localhost: answers GetExternalIPAddress, refuses the first
    /// AddPortMapping with "only permanent leases" and accepts the retry.
    #[test]
    fn upnp_mapping_against_a_fake_router() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..3 {
                let (mut c, _) = l.accept().unwrap();
                let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
                let mut req = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let n = c.read(&mut buf).unwrap();
                    req.extend_from_slice(&buf[..n]);
                    let t = String::from_utf8_lossy(&req);
                    if let Some((h, b)) = t.split_once("\r\n\r\n") {
                        let len: usize = header(h, "content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
                        if b.len() >= len {
                            break;
                        }
                    }
                }
                let t = String::from_utf8_lossy(&req).into_owned();
                let (code, body) = if t.contains("#GetExternalIPAddress") {
                    (200, "<s:Envelope><s:Body><u:GetExternalIPAddressResponse><NewExternalIPAddress>203.0.113.7</NewExternalIPAddress></u:GetExternalIPAddressResponse></s:Body></s:Envelope>")
                } else if t.contains("<NewLeaseDuration>3600</NewLeaseDuration>") {
                    (500, "<s:Envelope><s:Body><s:Fault><detail><UPnPError><errorCode>725</errorCode></UPnPError></detail></s:Fault></s:Body></s:Envelope>")
                } else {
                    (200, "<s:Envelope><s:Body><u:AddPortMappingResponse/></s:Body></s:Envelope>")
                };
                seen.push(t);
                let _ = write!(c, "HTTP/1.1 {code} X\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            }
            seen
        });
        let control = format!("http://127.0.0.1:{port}/ctl/IPConn");
        let service = "urn:schemas-upnp-org:service:WANIPConnection:1".to_string();
        let router = Router { via: Via::Upnp { control, service, internal: Ipv4Addr::new(192, 168, 1, 20) }, external_ip: None };
        let m = map(&router, 47819, 51234, 3600).unwrap();
        assert_eq!((m.external_ip, m.external_port, m.lease_secs), (Ipv4Addr::new(203, 0, 113, 7), 51234, 0));
        let seen = server.join().unwrap();
        assert!(seen[2].contains("<NewInternalClient>192.168.1.20</NewInternalClient>"));
        assert!(seen[2].contains("<NewLeaseDuration>0</NewLeaseDuration>"));
        assert!(seen[2].contains("SOAPAction: \"urn:schemas-upnp-org:service:WANIPConnection:1#AddPortMapping\""));
    }

    /// Read-only look at the real router: discovery and its internet address, no mapping.
    /// `cargo test -- --ignored discover_real_router --nocapture`
    #[test]
    #[ignore]
    fn discover_real_router() {
        let t = Instant::now();
        let r = discover();
        println!("discover() -> {r:?} in {} ms", t.elapsed().as_millis());
        println!("local: {:?}", win::local_addrs());
    }

    #[test]
    fn natpmp_against_a_fake_gateway() {
        let gw = UdpSocket::bind("127.0.0.1:5351");
        let Ok(gw) = gw else { return }; // port taken on this machine: nothing to test against
        let t = std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            for _ in 0..2 {
                let (n, from) = gw.recv_from(&mut buf).unwrap();
                let reply: Vec<u8> = if n == 2 {
                    vec![0, 128, 0, 0, 0, 0, 0, 1, 198, 51, 100, 4]
                } else {
                    let mut r = vec![0, 130, 0, 0, 0, 0, 0, 1];
                    r.extend_from_slice(&buf[4..6]);
                    r.extend_from_slice(&40001u16.to_be_bytes());
                    r.extend_from_slice(&7200u32.to_be_bytes());
                    r
                };
                gw.send_to(&reply, from).unwrap();
            }
        });
        let router = Router { via: Via::NatPmp { gateway: Ipv4Addr::LOCALHOST }, external_ip: None };
        let m = map(&router, 47819, 40000, 7200).unwrap();
        assert_eq!((m.external_ip, m.external_port, m.lease_secs), (Ipv4Addr::new(198, 51, 100, 4), 40001, 7200));
        t.join().unwrap();
    }
}
