//! The network half of settings sync: TCP framing, LAN-only checks,
//! finding the PC from the headset, and the background service.
//!
//! Ports (TCP for sync, UDP of the same number for discovery) are per app,
//! see `sync_schema.rs`. The headset connects OUT to the PC. The PC copy
//! listens, but only while sync is on and a Steam Frame is the connected
//! headset, so a PC without a Frame never opens a port. On Windows the
//! first bind may show the firewall prompt: allow it on private networks.
//!
//! Finding the PC, in order:
//! 1. The Steam Link peer: the remote address of `vrlink`'s sockets in
//!    /proc/net/{tcp,udp}[6] (the PC is the streaming peer).
//! 2. A UDP broadcast probe on the LAN, which the PC copy answers.

use super::*;
use anyhow::Context as _;
use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};

/// Addresses a peer may connect from / be found at: private, link-local
/// or loopback. Never a public address.
pub fn is_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => a.is_private() || a.is_link_local() || a.is_loopback(),
        IpAddr::V6(a) => {
            if let Some(v4) = a.to_ipv4_mapped() {
                return is_lan_ip(IpAddr::V4(v4));
            }
            let seg = a.segments()[0];
            a.is_loopback() || (seg & 0xfe00) == 0xfc00 || (seg & 0xffc0) == 0xfe80
        }
    }
}

// ── Framing ───────────────────────────────────────────────────────────

/// Messages as a 4-byte big-endian length and JSON.
pub struct TcpTransport {
    s: TcpStream,
    buf: Vec<u8>,
}

impl TcpTransport {
    pub fn new(s: TcpStream) -> TcpTransport {
        let _ = s.set_nodelay(true);
        let _ = s.set_write_timeout(Some(Duration::from_secs(10)));
        TcpTransport { s, buf: Vec::new() }
    }

    fn frame(&mut self) -> Result<Option<Msg>> {
        if self.buf.len() < 4 {
            return Ok(None);
        }
        let len = u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]) as usize;
        if len > MAX_MESSAGE {
            bail!("message of {len} bytes refused");
        }
        if self.buf.len() < 4 + len {
            return Ok(None);
        }
        let m = serde_json::from_slice(&self.buf[4..4 + len]).context("unreadable message")?;
        self.buf.drain(..4 + len);
        Ok(Some(m))
    }
}

impl Transport for TcpTransport {
    fn send(&mut self, m: &Msg) -> Result<()> {
        let body = serde_json::to_vec(m)?;
        if body.len() > MAX_MESSAGE {
            bail!("message too large");
        }
        let mut out = (body.len() as u32).to_be_bytes().to_vec();
        out.extend_from_slice(&body);
        self.s.write_all(&out)?;
        Ok(())
    }

    fn recv(&mut self, wait: Duration) -> Result<Option<Msg>> {
        if let Some(m) = self.frame()? {
            return Ok(Some(m));
        }
        self.s.set_read_timeout(Some(wait.max(Duration::from_millis(1))))?;
        let mut tmp = [0u8; 8192];
        match self.s.read(&mut tmp) {
            Ok(0) => bail!("connection closed"),
            Ok(n) => {
                self.buf.extend_from_slice(&tmp[..n]);
                self.frame()
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }
}

// ── Finding the PC ────────────────────────────────────────────────────

/// Remote addresses in a /proc/net table (`tcp`: established only) whose
/// socket inode is one of `inodes`.
pub fn parse_net_table(text: &str, inodes: &HashSet<u64>, tcp: bool) -> Vec<IpAddr> {
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 10 {
            continue;
        }
        if tcp && f[3] != "01" {
            continue;
        }
        let Ok(inode) = f[9].parse::<u64>() else {
            continue;
        };
        if !inodes.contains(&inode) {
            continue;
        }
        let Some((addr, _port)) = f[2].rsplit_once(':') else {
            continue;
        };
        if let Some(ip) = parse_proc_addr(addr) {
            if !ip.is_unspecified() && !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    out
}

/// "0501A8C0" (IPv4) or 32 hex digits (IPv6): 32-bit words in host
/// (little-endian) order.
pub fn parse_proc_addr(h: &str) -> Option<IpAddr> {
    let word = |s: &str| u32::from_str_radix(s, 16).ok().map(|n| n.to_le_bytes());
    match h.len() {
        8 => word(h).map(|b| IpAddr::V4(Ipv4Addr::from(b))),
        32 => {
            let mut b = [0u8; 16];
            for i in 0..4 {
                b[i * 4..i * 4 + 4].copy_from_slice(&word(&h[i * 8..i * 8 + 8])?);
            }
            Some(IpAddr::V6(Ipv6Addr::from(b)))
        }
        _ => None,
    }
}

/// Where Steam Link's streaming sockets point (Linux only; empty
/// elsewhere or when nothing is readable). `is_stream` names the
/// processes (`comm`) to look at.
pub fn stream_peers(is_stream: impl Fn(&str) -> bool) -> Vec<IpAddr> {
    #[cfg(target_os = "linux")]
    {
        let mut inodes = HashSet::new();
        let Ok(dir) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        for p in dir.flatten() {
            let path = p.path();
            if !std::fs::read_to_string(path.join("comm")).is_ok_and(|c| is_stream(c.trim())) {
                continue;
            }
            let Ok(fds) = std::fs::read_dir(path.join("fd")) else {
                continue;
            };
            for fd in fds.flatten() {
                if let Ok(l) = std::fs::read_link(fd.path()) {
                    let l = l.to_string_lossy().into_owned();
                    if let Some(n) = l.strip_prefix("socket:[").and_then(|r| r.strip_suffix(']')) {
                        if let Ok(n) = n.parse() {
                            inodes.insert(n);
                        }
                    }
                }
            }
        }
        let mut out: Vec<IpAddr> = Vec::new();
        for (file, tcp) in [("tcp", true), ("tcp6", true), ("udp", false), ("udp6", false)] {
            if let Ok(t) = std::fs::read_to_string(format!("/proc/net/{file}")) {
                for ip in parse_net_table(&t, &inodes, tcp) {
                    // ::ffff:a.b.c.d is the same host as a.b.c.d.
                    let ip = match ip {
                        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
                        v4 => v4,
                    };
                    if is_lan_ip(ip) && !ip.is_loopback() && !out.contains(&ip) {
                        out.push(ip);
                    }
                }
            }
        }
        out
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = is_stream;
        Vec::new()
    }
}

fn probe_text(schema: &Schema) -> String {
    format!("rssync? {} {}", schema.app, PROTOCOL)
}

fn reply_text(schema: &Schema) -> String {
    format!("rssync! {} {} {}", schema.app, PROTOCOL, schema.port)
}

/// Ask the LAN for a PC copy of this app (UDP broadcast); the hosts that
/// answer, LAN addresses only.
pub fn discover(schema: &Schema, wait: Duration) -> Vec<SocketAddr> {
    let Ok(sock) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else {
        return Vec::new();
    };
    let _ = sock.set_broadcast(true);
    let _ = sock.set_read_timeout(Some(Duration::from_millis(100)));
    let msg = probe_text(schema);
    let _ = sock.send_to(msg.as_bytes(), (Ipv4Addr::BROADCAST, schema.port));
    let want = reply_text(schema);
    let end = Instant::now() + wait;
    let mut found = Vec::new();
    let mut buf = [0u8; 256];
    while Instant::now() < end {
        if let Ok((n, from)) = sock.recv_from(&mut buf) {
            if &buf[..n] == want.as_bytes() && is_lan_ip(from.ip()) {
                let a = SocketAddr::new(from.ip(), schema.port);
                if !found.contains(&a) {
                    found.push(a);
                }
            }
        }
    }
    found
}

// ── The service ───────────────────────────────────────────────────────

/// What the app tells the service, every tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Wants {
    /// The "Sync settings" toggle.
    pub enabled: bool,
    /// Headset copy: Steam Link is streaming a PC.
    pub streaming: bool,
    /// PC copy: the connected headset is a Steam Frame.
    pub frame_headset: bool,
}

impl Wants {
    fn wanted(&self, role: Role) -> bool {
        self.enabled
            && match role {
                Role::Headset => self.streaming,
                Role::Pc => self.frame_headset,
            }
    }
}

/// Owns the background thread that connects (headset) or listens (PC).
pub struct Service<T> {
    hub: Arc<Hub<T>>,
    ctx: Arc<Mutex<Wants>>,
    stop: Arc<AtomicBool>,
    role: Role,
}

impl<T: Serialize + DeserializeOwned + Send + Sync + 'static> Service<T> {
    /// `is_stream`: recognises Steam Link's processes by name (headset).
    pub fn start(
        hub: Arc<Hub<T>>,
        role: Role,
        is_stream: fn(&str) -> bool,
    ) -> Service<T> {
        let ctx = Arc::new(Mutex::new(Wants::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (h, c, s) = (hub.clone(), ctx.clone(), stop.clone());
        let spawned = std::thread::Builder::new()
            .name("settings-sync".into())
            .spawn(move || serve(h, c, s, role, is_stream));
        if let Err(e) = spawned {
            tracing::warn!("sync: thread: {e}");
        }
        Service {
            hub,
            ctx,
            stop,
            role,
        }
    }

    pub fn set_context(&self, c: Wants) {
        let mut g = self.ctx.lock().unwrap_or_else(|e| e.into_inner());
        if *g != c {
            *g = c;
        }
        if !c.enabled {
            self.hub.set_status(Status::Off);
        } else if self.hub.status() == Status::Off {
            self.hub.set_status(Status::NotConnected);
        }
    }

    pub fn hub(&self) -> &Arc<Hub<T>> {
        &self.hub
    }

    /// The line for the settings page.
    pub fn status_line(&self) -> String {
        self.hub.status_line(self.role)
    }
}

impl<T> Drop for Service<T> {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn pause(stop: &AtomicBool, total: Duration) {
    let end = Instant::now() + total;
    while Instant::now() < end && !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn serve<T: Serialize + DeserializeOwned + Send + Sync + 'static>(
    hub: Arc<Hub<T>>,
    ctx: Arc<Mutex<Wants>>,
    stop: Arc<AtomicBool>,
    role: Role,
    is_stream: fn(&str) -> bool,
) {
    let schema = hub.schema();
    let get = || *ctx.lock().unwrap_or_else(|e| e.into_inner());
    let should_stop = || stop.load(Ordering::SeqCst) || !get().wanted(role);
    let mut listener: Option<(TcpListener, Option<UdpSocket>)> = None;
    while !stop.load(Ordering::SeqCst) {
        let c = get();
        if !c.wanted(role) {
            listener = None;
            pause(&stop, Duration::from_millis(500));
            continue;
        }
        match role {
            Role::Headset => {
                hub.set_status(Status::Searching);
                let mut candidates: Vec<SocketAddr> = stream_peers(is_stream)
                    .into_iter()
                    .map(|ip| SocketAddr::new(ip, schema.port))
                    .collect();
                let mut tried_discovery = false;
                let mut connected = false;
                loop {
                    for addr in std::mem::take(&mut candidates) {
                        if should_stop() {
                            break;
                        }
                        let Ok(s) = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
                        else {
                            continue;
                        };
                        connected = true;
                        tracing::info!("sync: connected to {addr}");
                        let mut tr = TcpTransport::new(s);
                        if let Err(e) = run_session(&*hub, role, &mut tr, &should_stop) {
                            tracing::info!("sync: session ended: {e:#}");
                        }
                        break;
                    }
                    if connected || tried_discovery || should_stop() {
                        break;
                    }
                    tried_discovery = true;
                    candidates = discover(schema, Duration::from_millis(1500));
                }
                hub.set_status(Status::NotConnected);
                // Back off before looking again.
                pause(&stop, Duration::from_secs(if connected { 3 } else { 10 }));
            }
            Role::Pc => {
                if listener.is_none() {
                    match TcpListener::bind((Ipv4Addr::UNSPECIFIED, schema.port)) {
                        Ok(l) => {
                            let _ = l.set_nonblocking(true);
                            let udp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, schema.port))
                                .and_then(|u| u.set_nonblocking(true).map(|_| u))
                                .map_err(|e| tracing::debug!("sync: discovery socket: {e}"))
                                .ok();
                            tracing::info!("sync: listening on port {}", schema.port);
                            listener = Some((l, udp));
                        }
                        Err(e) => {
                            tracing::warn!("sync: port {}: {e}", schema.port);
                            pause(&stop, Duration::from_secs(10));
                            continue;
                        }
                    }
                }
                let Some((l, udp)) = &listener else { continue };
                if let Some(u) = udp {
                    answer_probes(u, schema);
                }
                match l.accept() {
                    Ok((s, from)) => {
                        if !is_lan_ip(from.ip()) {
                            tracing::warn!("sync: refused a connection from {}", from.ip());
                            continue;
                        }
                        let _ = s.set_nonblocking(false);
                        tracing::info!("sync: connection from {}", from.ip());
                        let mut tr = TcpTransport::new(s);
                        if let Err(e) = run_session(&*hub, role, &mut tr, &should_stop) {
                            tracing::info!("sync: session ended: {e:#}");
                        }
                        hub.set_status(Status::NotConnected);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        pause(&stop, Duration::from_millis(100));
                    }
                    Err(e) => {
                        tracing::debug!("sync: accept: {e}");
                        pause(&stop, Duration::from_millis(500));
                    }
                }
            }
        }
    }
}

fn answer_probes(u: &UdpSocket, schema: &Schema) {
    let want = probe_text(schema);
    let mut buf = [0u8; 256];
    for _ in 0..8 {
        match u.recv_from(&mut buf) {
            Ok((n, from)) => {
                if &buf[..n] == want.as_bytes() && is_lan_ip(from.ip()) {
                    let _ = u.send_to(reply_text(schema).as_bytes(), from);
                }
            }
            Err(_) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(default)]
    struct P {
        theme: String,
        machine: String,
    }
    static SCHEMA: Schema = Schema {
        app: "NetTest",
        port: 1,
        synced: &["theme"],
        device: &["machine"],
        atomic: &[],
        empty_lists: &[],
        empty_maps: &[],
    };

    fn dir(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("syncnet-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn only_lan_addresses_are_accepted() {
        let ok = ["192.168.1.20", "10.0.0.5", "172.16.3.4", "169.254.1.1", "127.0.0.1", "fd12::1", "fe80::1", "::1", "::ffff:192.168.0.2"];
        let bad = ["8.8.8.8", "172.32.0.1", "100.64.0.1", "2001:db8::1", "::ffff:1.2.3.4"];
        for a in ok {
            assert!(is_lan_ip(a.parse().unwrap()), "{a}");
        }
        for a in bad {
            assert!(!is_lan_ip(a.parse().unwrap()), "{a}");
        }
    }

    #[test]
    fn proc_net_tables_name_the_streaming_peer() {
        let tcp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 0100A8C0:C350 0501A8C0:1F90 01 00000000:00000000 00:00000000 00000000  1000        0 4242 1 0 0\n\
   1: 0100A8C0:C351 0601A8C0:1F90 06 00000000:00000000 00:00000000 00000000  1000        0 4242 1 0 0\n\
   2: 0100A8C0:C352 0701A8C0:1F90 01 00000000:00000000 00:00000000 00000000  1000        0 9999 1 0 0\n";
        let inodes: HashSet<u64> = [4242].into();
        // 192.168.1.5 is established; the TIME_WAIT row and other inodes are not.
        assert_eq!(
            parse_net_table(tcp, &inodes, true),
            vec!["192.168.1.5".parse::<IpAddr>().unwrap()]
        );
        let udp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops\n\
   0: 0100A8C0:C350 0501A8C0:1F90 01 00000000:00000000 00:00000000 00000000  1000        0 4242 2 0 0\n\
   1: 00000000:C351 00000000:0000 07 00000000:00000000 00:00000000 00000000  1000        0 4242 2 0 0\n";
        assert_eq!(parse_net_table(udp, &inodes, false).len(), 1, "unconnected socket skipped");
        assert_eq!(
            parse_proc_addr("00000000000000000000000001000000"),
            Some(IpAddr::V6(Ipv6Addr::LOCALHOST))
        );
        assert_eq!(parse_proc_addr("zz"), None);
    }

    #[test]
    fn oversized_and_garbage_frames_are_refused() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let mut c = TcpStream::connect(addr).unwrap();
        let (s, _) = l.accept().unwrap();
        let mut tr = TcpTransport::new(s);
        c.write_all(&((MAX_MESSAGE as u32 + 1).to_be_bytes())).unwrap();
        assert!(tr.recv(Duration::from_millis(200)).is_err());
        let (s2, _) = {
            let mut c2 = TcpStream::connect(addr).unwrap();
            c2.write_all(&5u32.to_be_bytes()).unwrap();
            c2.write_all(b"nope!").unwrap();
            std::mem::forget(c2);
            l.accept().unwrap()
        };
        let mut tr2 = TcpTransport::new(s2);
        assert!(tr2.recv(Duration::from_millis(300)).is_err());
    }

    /// The real TCP transport on localhost, two hubs, a migration and a
    /// live change.
    #[test]
    fn two_copies_sync_over_localhost_tcp() {
        let mut pc = Hub::<P>::new(&SCHEMA, &dir("pc"));
        let mut hs = Hub::<P>::new(&SCHEMA, &dir("hs"));
        pc.debounce = Duration::from_millis(30);
        hs.debounce = Duration::from_millis(30);
        let (pc, hs) = (Arc::new(pc), Arc::new(hs));
        let mut pc_s = P {
            theme: "pink".into(),
            machine: "desktop".into(),
        };
        let mut hs_s = P {
            theme: "teal".into(),
            machine: "frame".into(),
        };
        pc.exchange(&mut pc_s);
        hs.exchange(&mut hs_s);
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let (p2, st) = (pc.clone(), stop.clone());
        let t_pc = std::thread::spawn(move || {
            let (s, from) = l.accept().unwrap();
            assert!(is_lan_ip(from.ip()));
            run_session(&*p2, Role::Pc, &mut TcpTransport::new(s), &|| st.load(Ordering::SeqCst))
        });
        let (h2, st) = (hs.clone(), stop.clone());
        let t_hs = std::thread::spawn(move || {
            let s = TcpStream::connect(addr).unwrap();
            run_session(&*h2, Role::Headset, &mut TcpTransport::new(s), &|| st.load(Ordering::SeqCst))
        });
        let wait = |f: &mut dyn FnMut() -> bool| {
            for _ in 0..250 {
                if f() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            false
        };
        assert!(wait(&mut || {
            hs.exchange(&mut hs_s);
            pc.exchange(&mut pc_s);
            hs_s.theme == "pink"
        }));
        assert_eq!(hs_s.machine, "frame");
        std::thread::sleep(Duration::from_millis(5));
        pc_s.theme = "blue".into();
        assert!(wait(&mut || {
            hs.exchange(&mut hs_s);
            pc.exchange(&mut pc_s);
            hs_s.theme == "blue"
        }));
        stop.store(true, Ordering::SeqCst);
        t_pc.join().unwrap().unwrap();
        t_hs.join().unwrap().unwrap();
    }
}
