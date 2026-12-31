//! Terminates TCP in user space behind a TUN device; the Linux kernel is always the peer.
//! `userspace-tcp-bench <smoltcp|smoltcp-split|lwip> <mtu> <idle connections>` prints one table row.
use smoltcp::{
    iface::{Config, Interface, SocketHandle, SocketSet},
    phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken},
    socket::tcp,
    time::Instant as T,
    wire::{HardwareAddress, IpAddress, IpCidr, Ipv4Address},
};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    os::fd::RawFd,
    sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    sync::Arc,
    time::{Duration, Instant},
};

const SINK: u16 = 1;
const SOURCE: u16 = 2;
const ECHO: u16 = 3;
const IDLE: u16 = 4;

extern "C" {
    fn lw_start(fd: i32, mtu: i32);
    fn lw_read() -> i32;
    fn lw_wait() -> i32;
}

fn sh(c: &str) {
    assert!(std::process::Command::new("sh").args(["-c", c]).status().unwrap().success(), "{c}");
}

fn tun(mtu: usize) -> RawFd {
    unsafe {
        let fd = libc::open(c"/dev/net/tun".as_ptr(), libc::O_RDWR | libc::O_NONBLOCK);
        assert!(fd >= 0, "open tun");
        let mut r: libc::ifreq = std::mem::zeroed();
        for (d, s) in r.ifr_name.iter_mut().zip(b"bench0") {
            *d = *s as _;
        }
        r.ifr_ifru.ifru_flags = (libc::IFF_TUN | libc::IFF_NO_PI) as _;
        assert!(libc::ioctl(fd, libc::TUNSETIFF as _, &r) == 0, "TUNSETIFF");
        sh(&format!("ip addr add 10.9.0.1/24 dev bench0 && ip link set bench0 mtu {mtu} txqueuelen 10000 up"));
        fd
    }
}

fn wait(fd: RawFd, ms: i32) {
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    unsafe { libc::poll(&mut p, 1, ms) };
}

/// CPU time of the calling thread, or of the thread whose clock was handed over.
fn cpu(clock: i32) -> f64 {
    unsafe {
        let mut t: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(clock, &mut t);
        t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
    }
}

struct Tun {
    fd: RawFd,
    mtu: usize,
    buf: Vec<u8>,
    out: Vec<u8>,
    left: usize,
}
struct Rx<'a>(&'a [u8]);
struct Tx<'a>(RawFd, &'a mut Vec<u8>);
impl RxToken for Rx<'_> {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(self.0)
    }
}
impl TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, n: usize, f: F) -> R {
        let r = f(&mut self.1[..n]);
        unsafe { libc::write(self.0, self.1.as_ptr().cast(), n) };
        r
    }
}
impl Device for Tun {
    type RxToken<'a> = Rx<'a>;
    type TxToken<'a> = Tx<'a>;
    fn receive(&mut self, _: T) -> Option<(Rx<'_>, Tx<'_>)> {
        if self.left == 0 {
            return None;
        }
        let n = unsafe { libc::read(self.fd, self.buf.as_mut_ptr().cast(), self.buf.len()) };
        if n <= 0 {
            self.left = 0;
            return None;
        }
        self.left -= 1;
        Some((Rx(&self.buf[..n as usize]), Tx(self.fd, &mut self.out)))
    }
    fn transmit(&mut self, _: T) -> Option<Tx<'_>> {
        Some(Tx(self.fd, &mut self.out))
    }
    fn capabilities(&self) -> DeviceCapabilities {
        let mut c = DeviceCapabilities::default();
        c.medium = Medium::Ip;
        c.max_transmission_unit = self.mtu;
        c
    }
}

fn smol(fd: RawFd, mtu: usize) {
    let mut d = Tun { fd, mtu, buf: vec![0; 65536], out: vec![0; 65536], left: 0 };
    let t0 = Instant::now();
    let now = || T::from_micros(t0.elapsed().as_micros() as i64);
    let mut i = Interface::new(Config::new(HardwareAddress::Ip), &mut d, now());
    i.update_ip_addrs(|a| a.push(IpCidr::new(IpAddress::v4(10, 9, 0, 2), 24)).unwrap());
    i.routes_mut().add_default_ipv4_route(Ipv4Address::new(10, 9, 0, 1)).unwrap();
    let mut set = SocketSet::new(vec![]);
    let listen = |set: &mut SocketSet, kind: u16| {
        let n = if kind == SINK || kind == SOURCE { 1 << 20 } else { 1 << 16 };
        let mut s = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; n]), tcp::SocketBuffer::new(vec![0; n]));
        s.set_nagle_enabled(false);
        s.listen(5000 + kind).unwrap();
        set.add(s)
    };
    let mut open: Vec<(SocketHandle, u16)> = vec![];
    // eight waiting per port, so that a burst of new connections is not refused
    let mut ready: Vec<(SocketHandle, u16)> =
        [SINK, SOURCE, ECHO, IDLE].iter().flat_map(|k| [*k; 8]).map(|k| (listen(&mut set, k), k)).collect();
    let (zero, mut junk) = (vec![0u8; 65536], vec![0u8; 65536]);
    loop {
        d.left = 64;
        i.poll(now(), &mut d, &mut set);
        for x in ready.iter_mut() {
            if set.get::<tcp::Socket>(x.0).state() != tcp::State::Listen {
                open.push(*x);
                x.0 = listen(&mut set, x.1);
            }
        }
        // the application side only looks at connections that can have work; idle ones are skipped
        let mut wrote = false;
        open.retain(|(h, k)| {
            if *k == IDLE {
                return true;
            }
            let s = set.get_mut::<tcp::Socket>(*h);
            match *k {
                SOURCE => while s.can_send() && s.send_slice(&zero).unwrap_or(0) > 0 { wrote = true },
                _ => while s.can_recv() {
                    let n = s.recv_slice(&mut junk).unwrap_or(0);
                    wrote = true;
                    if *k == ECHO {
                        let _ = s.send_slice(&junk[..n]);
                    }
                },
            }
            if s.state() == tcp::State::CloseWait {
                s.close();
                wrote = true;
            }
            if matches!(s.state(), tcp::State::Closed | tcp::State::TimeWait) {
                set.remove(*h);
                return false;
            }
            true
        });
        if wrote {
            d.left = 0;
            i.poll(now(), &mut d, &mut set);
        }
        let ms = i.poll_delay(now(), &set).map_or(1000, |t| t.total_millis().min(1000) as i32);
        wait(fd, ms);
    }
}

/// One packet in, any number out: what a single connection sees of the TUN device.
struct One<'b> {
    fd: RawFd,
    mtu: usize,
    pkt: Option<&'b [u8]>,
    out: &'b mut Vec<u8>,
}
impl Device for One<'_> {
    type RxToken<'a> = Rx<'a> where Self: 'a;
    type TxToken<'a> = Tx<'a> where Self: 'a;
    fn receive(&mut self, _: T) -> Option<(Rx<'_>, Tx<'_>)> {
        let p = self.pkt.take()?;
        Some((Rx(p), Tx(self.fd, self.out)))
    }
    fn transmit(&mut self, _: T) -> Option<Tx<'_>> {
        Some(Tx(self.fd, self.out))
    }
    fn capabilities(&self) -> DeviceCapabilities {
        let mut c = DeviceCapabilities::default();
        c.medium = Medium::Ip;
        c.max_transmission_unit = self.mtu;
        c
    }
}

/// Same smoltcp, but every connection sits in a set of its own behind a hash map and an ordered
/// timer queue, so a packet or a timer only ever touches the connection it belongs to.
fn split(fd: RawFd, mtu: usize) {
    use std::collections::{BTreeSet, HashMap};
    type Key = (u32, u16, u16);
    struct Conn {
        set: SocketSet<'static>,
        h: SocketHandle,
        due: Option<T>,
        dirty: bool,
    }
    let t0 = Instant::now();
    let now = || T::from_micros(t0.elapsed().as_micros() as i64);
    let (mut buf, mut out) = (vec![0u8; 65536], vec![0u8; 65536]);
    let mut i = Interface::new(
        Config::new(HardwareAddress::Ip),
        &mut One { fd, mtu, pkt: None, out: &mut out },
        now(),
    );
    i.update_ip_addrs(|a| a.push(IpCidr::new(IpAddress::v4(10, 9, 0, 2), 24)).unwrap());
    i.routes_mut().add_default_ipv4_route(Ipv4Address::new(10, 9, 0, 1)).unwrap();
    let mut none = SocketSet::new(vec![]);
    let mut all: HashMap<Key, Conn> = HashMap::new();
    let mut timers: BTreeSet<(T, Key)> = BTreeSet::new();
    let mut work: Vec<Key> = vec![];
    let (zero, mut junk) = (vec![0u8; 65536], vec![0u8; 65536]);
    loop {
        for _ in 0..64 {
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
            let p = &buf[..n as usize];
            let l = (p[0] & 15) as usize * 4;
            if p[0] >> 4 != 4 || p[9] != 6 || p.len() < l + 20 {
                continue;
            }
            let k: Key = (
                u32::from_be_bytes([p[12], p[13], p[14], p[15]]),
                u16::from_be_bytes([p[l], p[l + 1]]),
                u16::from_be_bytes([p[l + 2], p[l + 3]]),
            );
            let kind = k.2.wrapping_sub(5000);
            if p[l + 13] & 0x12 == 2 && (SINK..=IDLE).contains(&kind) && !all.contains_key(&k) {
                let n = if kind == SINK || kind == SOURCE { 1 << 20 } else { 1 << 16 };
                let mut s = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; n]), tcp::SocketBuffer::new(vec![0; n]));
                s.set_nagle_enabled(false);
                s.listen(k.2).unwrap();
                let mut set = SocketSet::new(vec![]);
                let h = set.add(s);
                all.insert(k, Conn { set, h, due: None, dirty: false });
            }
            let mut d = One { fd, mtu, pkt: Some(p), out: &mut out };
            match all.get_mut(&k) {
                Some(c) => {
                    i.poll_ingress_single(now(), &mut d, &mut c.set);
                    if !c.dirty {
                        c.dirty = true;
                        work.push(k);
                    }
                }
                None => {
                    i.poll_ingress_single(now(), &mut d, &mut none);
                }
            }
        }
        let t = now();
        while let Some(&(at, k)) = timers.first() {
            if at > t {
                break;
            }
            timers.pop_first();
            let c = all.get_mut(&k).unwrap();
            c.due = None;
            if !c.dirty {
                c.dirty = true;
                work.push(k);
            }
        }
        for k in work.drain(..) {
            let c = all.get_mut(&k).unwrap();
            c.dirty = false;
            let kind = k.2 - 5000;
            let s = c.set.get_mut::<tcp::Socket>(c.h);
            if kind == SOURCE {
                while s.can_send() && s.send_slice(&zero).unwrap_or(0) > 0 {}
            } else {
                while s.can_recv() {
                    let n = s.recv_slice(&mut junk).unwrap_or(0);
                    if kind == ECHO {
                        let _ = s.send_slice(&junk[..n]);
                    }
                }
            }
            if s.state() == tcp::State::CloseWait {
                s.close();
            }
            let mut d = One { fd, mtu, pkt: None, out: &mut out };
            while i.poll_egress(now(), &mut d, &mut c.set) != smoltcp::iface::PollResult::None {}
            if let Some(at) = c.due.take() {
                timers.remove(&(at, k));
            }
            if matches!(c.set.get::<tcp::Socket>(c.h).state(), tcp::State::Closed | tcp::State::TimeWait) {
                all.remove(&k);
                continue;
            }
            if let Some(at) = i.poll_at(now(), &c.set) {
                c.due = Some(at);
                timers.insert((at, k));
            }
        }
        let ms = timers.first().map_or(1000, |x| {
            let t = now();
            if x.0 <= t { 0 } else { ((x.0 - t).total_micros().div_ceil(1000)).min(1000) as i32 }
        });
        wait(fd, ms);
    }
}

fn lwip(fd: RawFd, mtu: usize) {
    unsafe {
        lw_start(fd, mtu as i32);
        loop {
            lw_read();
            wait(fd, lw_wait());
        }
    }
}

fn dial(kind: u16) -> std::io::Result<TcpStream> {
    let s = TcpStream::connect_timeout(&SocketAddr::from(([10, 9, 0, 2], 5000 + kind)), Duration::from_secs(3))?;
    s.set_nodelay(true)?;
    s.set_read_timeout(Some(Duration::from_secs(3)))?;
    s.set_write_timeout(Some(Duration::from_secs(3)))?;
    Ok(s)
}

/// (Gbit/s, Gbit per CPU second of the stack)
fn bulk(kind: u16, n: usize, clock: i32) -> (f64, f64) {
    let (sum, stop) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
    let l: Vec<_> = (0..n)
        .map(|_| {
            let (sum, stop) = (sum.clone(), stop.clone());
            std::thread::spawn(move || {
                let Ok(mut s) = dial(kind) else { return };
                let mut b = vec![0u8; 1 << 18];
                while !stop.load(Relaxed) {
                    match if kind == SOURCE { s.read(&mut b) } else { s.write(&b) } {
                        Ok(n) if n > 0 => sum.fetch_add(n as u64, Relaxed),
                        _ => break,
                    };
                }
            })
        })
        .collect();
    std::thread::sleep(Duration::from_millis(700));
    let (a, c, t) = (sum.load(Relaxed), cpu(clock), Instant::now());
    std::thread::sleep(Duration::from_secs(4));
    let (g, c, t) = ((sum.load(Relaxed) - a) as f64 * 8.0 / 1e9, cpu(clock) - c, t.elapsed().as_secs_f64());
    stop.store(true, Relaxed);
    l.into_iter().for_each(|j| drop(j.join()));
    std::thread::sleep(Duration::from_millis(300));
    (g / t, g / c.max(1e-6))
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (which, mtu, idle) = (a[1].clone(), a[2].parse::<usize>().unwrap(), a[3].parse::<usize>().unwrap());
    let fd = tun(mtu);
    let (tx, rx) = std::sync::mpsc::channel();
    let w = which.clone();
    std::thread::spawn(move || {
        let mut c = 0;
        unsafe { libc::pthread_getcpuclockid(libc::pthread_self(), &mut c) };
        tx.send(c).unwrap();
        match w.as_str() {
            "lwip" => lwip(fd, mtu),
            "smoltcp-split" => split(fd, mtu),
            _ => smol(fd, mtu),
        }
    });
    let clock = rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let quiet: Vec<_> = (0..idle).map(|i| dial(IDLE).unwrap_or_else(|e| panic!("idle {i}: {e}"))).collect();
    let c = cpu(clock);
    std::thread::sleep(Duration::from_secs(2));
    let rest = (cpu(clock) - c) / 2.0 * 100.0;

    let (down, dc) = bulk(SOURCE, 1, clock);
    let (up, uc) = bulk(SINK, 1, clock);
    let (many, mc) = bulk(SOURCE, 100, clock);

    let mut s = dial(ECHO).unwrap();
    let (mut n, mut b, t) = (0u32, [0u8; 1], Instant::now());
    while t.elapsed() < Duration::from_secs(2) {
        s.write_all(&b).unwrap();
        s.read_exact(&mut b).unwrap();
        n += 1;
    }
    let trips = n as f64 / t.elapsed().as_secs_f64();

    let (mut n, mut bad, t) = (0u32, 0u32, Instant::now());
    while t.elapsed() < Duration::from_secs(2) {
        let one = || -> std::io::Result<()> {
            let mut s = dial(ECHO)?;
            s.write_all(b"x")?;
            s.read_exact(&mut [0u8; 1])
        };
        if one().is_ok() { n += 1 } else { bad += 1 }
    }
    let conns = n as f64 / t.elapsed().as_secs_f64();
    println!("| {which} | {mtu} | {idle} | {down:.2} ({dc:.1}) | {up:.2} ({uc:.1}) | {many:.2} ({mc:.1}) | {trips:.0} | {conns:.0}{} | {rest:.2}% |", if bad > 0 { format!(", {bad} failed") } else { String::new() });
    drop(quiet);
    std::process::exit(0);
}
