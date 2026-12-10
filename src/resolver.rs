use std::collections::BTreeMap;
use std::fs;
use std::fs::{File, read_to_string};
use std::io::{BufRead, BufReader, ErrorKind, Read};
use std::net::IpAddr;
use std::time::Instant;

use std::sync::LazyLock;

use crate::pacdat::Proto;
use glob::glob;
use regex::Regex;
use crate::etc;

use crate::etc::log;
use crate::ipdata::IpData;

// $ cat /proc/net/tcp
//   sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
//    0: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 17335 1 0000000000000000 100 0 0 10 0
//    1: 0100007F:0277 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 17369 1 0000000000000000 100 0 0 10 0
//    2: 3500007F:0035 00000000:0000 0A 00000000:00000000 00:00000000 00000000   101        0 26818 1 0000000000000000 100 0 0 10 5
//    3: 0100007F:1538 00000000:0000 0A 00000000:00000000 00:00000000 00000000   129        0 25968 1 0000000000000000 100 0 0 10 0
//    4: 6D01A8C0:0016 5B01A8C0:AD3E 01 00000000:00000000 02:0009515A 00000000     0        0 87390 4 0000000000000000 20 4 31 10 89
//    5: 6D01A8C0:0016 5B01A8C0:AD42 01 00000000:00000000 02:00079E99 00000000     0        0 124241 2 0000000000000000 20 5 23 10 -1
// https://www.kernel.org/doc/Documentation/networking/proc_net_tcp.txt

static LINE_PAT: &str = r"^ *\d+: (\w{8,}:\w{4}) \w{8,}:\w{4} \w\w \w{8}:\w{8} \w{2}:\w{8} \d{8} +\d+ +\d+ +(\d+) +\d+ +\w+ +";
static LINE_REGEX: LazyLock<Regex> = LazyLock::new(||Regex::new(LINE_PAT).unwrap());
static PROC_REGEX: LazyLock<Regex> = LazyLock::new(||Regex::new(r".*/").unwrap());
static JUNK_REGEX: LazyLock<Regex> = LazyLock::new(||Regex::new(r"[:]").unwrap());
static WSPC_REGEX: LazyLock<Regex> = LazyLock::new(||Regex::new(r" .*").unwrap());

pub struct Resolver {
    dns_cache: BTreeMap<IpAddr, String>,
    pid_cache: BTreeMap<(Proto, IpAddr, u16), Option<u32>>,
    proc_cache: BTreeMap<u32, Option<String>>,
    services: BTreeMap<u16, String>,
    ipdata: IpData
}

impl Resolver {
    pub fn new() -> Self {
        let mut services:BTreeMap<u16, String> = BTreeMap::new();
        read_services(&mut services);
        Resolver::build(services, IpData::new())
    }

    fn build(services: BTreeMap<u16, String>, ipdata: IpData) -> Self {
        Resolver {
            dns_cache: BTreeMap::new(),
            pid_cache: BTreeMap::new(),
            proc_cache: BTreeMap::new(),
            services,
            ipdata
        }
    }

    pub fn resolve_pid(&mut self, sock_type: &Proto, addr: &IpAddr, port: u16) -> Option<u32> {
        let key = (*sock_type, *addr, port);
        *self.pid_cache.entry(key).or_insert_with(|| {
            let start = Instant::now();
            let ret = match resolve_socket_inode(sock_type, addr, port) {
                Some(inode) => pid_for_socket_inode(inode),
                None => None
            };
            log(format!("resolve_pid[{}:{}/{}] -> {:?} took {:?}", addr, port, etc::str(*sock_type), ret, start.elapsed()));
            ret
        })
    }

    pub fn resolve_proc(&mut self, pid: u32) -> Option<String> {
        self.proc_cache.entry(pid).or_insert_with(|| proc_for_pid(pid)).clone()
    }

    pub fn resolve_host(&mut self, addr: IpAddr) -> String {
        match self.dns_cache.get(&addr) {
            Some(host) => return host.to_string(),
            None => {}
        }

        let start = Instant::now();

        let host = match dns_lookup::lookup_addr(&addr) {
            Ok(host) => host,
            Err(_) => addr.to_string()
        };

        self.dns_cache.insert(addr, host.to_string());

        log(format!("resolve_host[{}] took {:?}", addr, start.elapsed()));

        host
    }

    pub fn resolve_service(&self, port:u16) -> String {
        match self.services.get(&port) {
            Some(service) => service.to_string(),
            None => port.to_string()
        }
    }

    pub fn resolve_cc(&self, addr:&IpAddr) -> String {
        self.ipdata.cc(addr)
    }

    pub fn resolve_company(&self, addr:&IpAddr) -> Option<String> {
        self.ipdata.company(addr)
    }
}

fn read_services(services:&mut BTreeMap<u16, String>) {
    read_services_from(services, "/etc/services");
}

fn read_services_from(services:&mut BTreeMap<u16, String>, path:&str) {
    static SERVICE_REGEX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\S+)\s+(\d+)/.*").unwrap());

    // missing/unreadable services file is not fatal: ports fall back to numeric
    let fh = match File::open(path) {
        Ok(fh) => fh,
        Err(err) => {
            log(format!("read_services[{}] open failed: {}", path, err));
            return;
        }
    };
    let reader = BufReader::new(fh);

    for line_res in reader.lines() {
        let line = match line_res {
            Ok(line) => line,
            Err(err) => {
                log(format!("read_services[{}] read failed: {}", path, err));
                continue;
            }
        };
        if let Some(captures) = SERVICE_REGEX.captures(&line) {
            if let (Some(name), Some(number)) = (captures.get(1), captures.get(2)) {
                match number.as_str().parse::<u16>() {
                    Ok(number) => {
                        services.insert(number, name.as_str().to_string());
                    }
                    Err(err) => {
                        log(format!("read_services[{}] skipping bad port in [{}]: {}", path, line, err));
                    }
                }
            }
        }
    }
}

fn proc_for_pid(pid:u32) -> Option<String> {
    let start = Instant::now();
    let path = format!("/proc/{}/cmdline", pid);
    // exited/unreadable process: degrade to None, callers display "?"
    let mut fh = match File::open(&path) {
        Ok(fh) => fh,
        Err(err) => {
            log(format!("proc_for_pid[{}] open {} failed: {} took {:?}", pid, path, err, start.elapsed()));
            return None;
        }
    };

    let mut buf = Vec::new();
    if let Err(err) = fh.read_to_end(&mut buf) {
        log(format!("proc_for_pid[{}] read {} failed: {} took {:?}", pid, path, err, start.elapsed()));
        return None;
    }
    // cmdline is not guaranteed valid UTF-8.
    let cmd = String::from_utf8_lossy(&buf);

    let mut proc = cmd.split(&['\0', ' ']).next().unwrap_or("").to_string();

    if proc.is_empty() {
        // empty cmdline (kernel threads): fall back to comm
        if let Ok(comm) = fs::read_to_string(format!("/proc/{}/comm", pid)) {
            proc = comm.trim().to_string();
        }
    }
    if proc.is_empty() {
        log(format!("proc_for_pid[{}] -> None (empty cmdline) took {:?}", pid, start.elapsed()));
        return None;
    }

    proc = PROC_REGEX.replace_all(&proc, "").to_string();
    proc = JUNK_REGEX.replace_all(&proc, "").to_string();
    proc = WSPC_REGEX.replace_all(&proc, "").to_string();

    log(format!("proc_for_pid[{}] -> {} took {:?}", pid, proc, start.elapsed()));

    Some(proc)
}

fn pid_for_socket_inode(inode:u32) -> Option<u32> {
    let seeking = format!("socket:[{}]", inode);

    let paths = match glob("/proc/*/fd/*") {
        Ok(paths) => paths,
        Err(err) => {
            log(format!("pid_for_socket_inode glob failed: {}", err));
            return None;
        }
    };

    for e in paths {
        match e {
            Ok(path) => {
                let link = match fs::read_link(&path) {
                    Ok(buf) => buf,
                    Err(err) => {
                        match err.kind() {
                            ErrorKind::NotFound => {}
                            _ => log(format!("read_link::{}", err))
                        }
                        continue
                    }
                };

                if link.to_str() == Some(seeking.as_str()) {
                    // unparsable pid in path: skip entry
                    let pid = path.components().nth(2)
                        .and_then(|c| c.as_os_str().to_str())
                        .and_then(|s| s.parse::<u32>().ok());
                    match pid {
                        Some(pid) => return Some(pid),
                        None => log(format!("pid_for_socket_inode: unparsable pid path {:?}", path))
                    }
                }
            }
            Err(err) => match err.error().kind() {
                ErrorKind::PermissionDenied => {},
                _ => log(format!("glob_err::{}", err))
            }
        }
    }
    return None;
}

fn resolve_socket_inode(sock_type:&Proto, addr:&IpAddr, port:u16) -> Option<u32> {
    let start = Instant::now();
    let key = create_key(addr, port);

    let file = "/proc/net/".to_string() + match *sock_type {
        Proto::Tcp => if addr.is_ipv6() { "tcp6" } else { "tcp" },
        Proto::Udp => if addr.is_ipv6() { "udp6" } else { "udp" },
    };

    let contents = match read_to_string(&file) {
        Ok(contents) => contents,
        Err(err) => {
            log(format!("resolve_socket_inode can't read {}: {}", file, err));
            return None;
        }
    };

    let mut header = true;
    for line in contents.lines() {
        if header {
            header = false;
        } else {
            let (hex_ip_port, inode) = extract_hex_ip_port_inode(line);
            if hex_ip_port == key {
                log(format!("resolve_socket_inode[{}:{}] took {:?}", addr, port, start.elapsed()));
                return Some(inode)
            }
        }
    }
    return None
}

fn extract_hex_ip_port_inode(line:&str) -> (String, u32) {
    // unparsable line/inode: degrade to ("?", 0), never panic
    if let Some(captures) = LINE_REGEX.captures(line) {
        if let (Some(hex_ip_port), Some(inode)) = (captures.get(1), captures.get(2)) {
            return match inode.as_str().parse::<u32>() {
                Ok(inode) => (hex_ip_port.as_str().to_string(), inode),
                Err(err) => {
                    log(format!("Failed to parse inode in [{}]: {}", line, err));
                    ("?".to_string(), 0)
                }
            };
        }
    }
    log(format!("Failed to parse/a [{}]", &line));
    ("?".to_string(), 0)
}

fn create_key(ip:&IpAddr, port:u16) -> String {
    let port_str = format!("{:04x}", port);
    match ip {
        IpAddr::V4(ipv4) => format!("{}:{}", to_hex_nbo(&ipv4.octets()), port_str),
        IpAddr::V6(ipv6) => format!("{}:{}", to_hex_nbo(&ipv6.octets()), port_str)
    }.to_uppercase()
}

fn to_hex_nbo(octets:&[u8]) -> String {
    // /proc/net format reverses bytes within each 4-byte word
    let mut ret = String::new();
    for word in octets.chunks(4) {
        for i in (0..word.len()).rev() {
            ret.push_str(format!("{:02X}", word[i]).as_str());
        }
    }
    ret
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, UdpSocket};
    use std::net::IpAddr::V4;
    use std::str::FromStr;

    use crate::pacdat::Proto;

    use crate::etc::log;
    use crate::ipdata::IpData;
    use std::collections::BTreeMap;

    use crate::resolver::{create_key, extract_hex_ip_port_inode, pid_for_socket_inode, proc_for_pid, read_services_from, resolve_socket_inode, Resolver, to_hex_nbo};

    fn _resolve_proc_old(sock_type: &Proto, addr: &IpAddr, port: u16) -> String {
        let mut resolver = Resolver::with_data(BTreeMap::new(), IpData::from_rows(&[], &[]));
        match resolver.resolve_pid(sock_type, addr, port) {
            None => "?".to_string(),
            Some(pid) => match resolver.resolve_proc(pid) {
                Some(proc) => proc,
                None => "?".to_string()
            }
        }
    }

    #[test]
    fn test_to_hex_nbo() {
        let oo: [u8; 4] = [192, 168, 1, 91];
        assert_eq!("5B01A8C0", to_hex_nbo(&oo));

        let oo2: [u8; 4] = Ipv4Addr::from_str("192.168.1.91").unwrap().octets();
        assert_eq!("5B01A8C0", to_hex_nbo(&oo2));

        let oov6: [u8; 16] = Ipv6Addr::from_str("fe80::2d56:de1f:eb7a").unwrap().octets();
        assert_eq!("000080FE00000000562D00007AEB1FDE", to_hex_nbo(&oov6));
    }

    #[test]
    fn test_create_key() {
        let addr = V4(Ipv4Addr::from_str("192.168.1.109").unwrap());
        let port = 22;
        assert_eq!("6D01A8C0:0016", create_key(&addr, port));
        // todo: ipv6
    }

    #[test]
    fn test_create_key_2() {
        let addr = V4(Ipv4Addr::from_str("127.0.0.1").unwrap());
        let port = 42431;
        assert_eq!("0100007F:A5BF", create_key(&addr, port));
        // todo: ipv6
    }

    #[test]
    fn test_ipv6() {
        println!("{}", format!("{:04x}", 35822));
    }

    #[test]
    fn test_extract() {
        let line = "13389: 00000000000000000000000000000000:8D7B 00000000000000000000000000000000:0000 07 00000000:00000000 00:00000000 00000000   122        0 18726 2 ffff912787654440 0";
        assert_eq!(("00000000000000000000000000000000:8D7B".to_string(), 18726), extract_hex_ip_port_inode(&line));
    }

    #[test]
    fn test_extract_unparsable_line_from_error_file() {
        // verbatim from ./error: must not panic
        let line = "  43: 0200000A:968C 21E0BA23:01BB 01 00000230:00000000 01:000003C4 0000000C  1000        0 231850 2 ffff9455edb3b780 12000 4 30 1 7                  ";
        assert_eq!(("?".to_string(), 0), extract_hex_ip_port_inode(line));
        assert_eq!(("?".to_string(), 0), extract_hex_ip_port_inode(""));
        assert_eq!(("?".to_string(), 0), extract_hex_ip_port_inode("not a proc line"));
    }

    #[test]
    fn test_extract_inode_overflow() {
        let line = "13389: 00000000000000000000000000000000:8D7B 00000000000000000000000000000000:0000 07 00000000:00000000 00:00000000 00000000   122        0 99999999999999999999 2 ffff912787654440 0";
        assert_eq!(("?".to_string(), 0), extract_hex_ip_port_inode(&line));
    }

    #[test]
    fn test_proc_for_pid_nonexistent() {
        assert_eq!(None, proc_for_pid(u32::MAX));
    }

    #[test]
    fn test_read_services_missing_file() {
        let mut services: BTreeMap<u16, String> = BTreeMap::new();
        read_services_from(&mut services, "/nonexistent/pacmon-services");
        assert!(services.is_empty());
    }

    #[test]
    fn test_read_services_skips_bad_lines() {
        let path = std::env::temp_dir().join(format!("pacmon-services-test-{}", std::process::id()));
        std::fs::write(&path, "http 80/tcp\nbogus 99999/tcp\n# comment\n\nhttps 443/tcp\n").unwrap();

        let mut services: BTreeMap<u16, String> = BTreeMap::new();
        read_services_from(&mut services, path.to_str().unwrap());

        let _ = std::fs::remove_file(&path);
        assert_eq!(Some("http".to_string()), services.get(&80).cloned());
        assert_eq!(Some("https".to_string()), services.get(&443).cloned());
        assert_eq!(2, services.len());
    }

    #[test]
    fn test_resolve_socket_inode_tcp() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        println!("{}", addr);
        let inode = resolve_socket_inode(&Proto::Tcp, &addr.ip(), addr.port());
        println!("{:?}", inode);
        assert!(inode.unwrap() > 0);
    }

    #[test]
    fn test_resolve_socket_inode_tcp_v6() {
        // skip on hosts without ipv6 loopback
        let listener = match TcpListener::bind("[::1]:0") {
            Ok(listener) => listener,
            Err(_) => return,
        };
        let addr = listener.local_addr().unwrap();
        println!("{}", addr);
        let inode = resolve_socket_inode(&Proto::Tcp, &addr.ip(), addr.port());
        println!("{:?}", inode);
        assert!(inode.unwrap() > 0);
    }

    #[test]
    fn test_resolve_socket_inode_udp() {
        let listener = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        println!("{}", addr);
        let inode = resolve_socket_inode(&Proto::Udp, &addr.ip(), addr.port());
        println!("{:?}", inode);
        assert!(inode.unwrap() > 0);
    }

    #[test]
    fn test_resolve_proc_tcp() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let proc = _resolve_proc_old(&Proto::Tcp, &addr.ip(), addr.port());
        assert!(proc.starts_with("pacmon-"));
    }

    #[test]
    fn test_resolve_proc_udp() {
        let listener = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        println!("{}", addr);
        let proc = _resolve_proc_old(&Proto::Udp, &addr.ip(), addr.port());
        assert!(proc.starts_with("pacmon-"));
    }

    #[test]
    fn test_pid_for_inode() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        println!("bound to {}", addr);

        let inode = resolve_socket_inode(&Proto::Tcp, &addr.ip(), addr.port()).unwrap();
        println!("socket inode: {:?}", inode);
        assert!(inode > 0);

        println!("pid (of test): {}", std::process::id());

        let pid = pid_for_socket_inode(inode);
        assert_eq!(pid.unwrap(), std::process::id());
    }

    #[test]
    fn test_proc_for_pid() {
        let pid = std::process::id();
        let proc = proc_for_pid(pid);
        println!("{:?}", proc);
        assert_eq!(true, proc.unwrap().starts_with("pacmon-"));
    }

    #[test]
    #[ignore]
    fn test_resolve_host() {
        // todo: determine ip dynamically //
        let addr = V4(Ipv4Addr::from_str("192.168.1.109").unwrap());
        let mut resolver = Resolver::with_data(BTreeMap::new(), IpData::from_rows(&[], &[]));
        let host = resolver.resolve_host(addr);
        assert_eq!("DEV", host);
    }

    #[test]
    fn test_resolve_service() {
        let mut services = BTreeMap::new();
        services.insert(80, "http".to_string());
        let resolver = Resolver::with_data(services, IpData::from_rows(&[], &[]));
        assert_eq!("http", resolver.resolve_service(80));
        assert_eq!("9934", resolver.resolve_service(9934));
    }
}

#[cfg(test)]
impl Resolver {
    // test-only: injected services/ipdata, no file reads
    pub fn with_data(services: BTreeMap<u16, String>, ipdata: IpData) -> Self {
        Resolver::build(services, ipdata)
    }
}
