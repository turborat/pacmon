use IpAddr::{V4, V6};
use std::collections::BTreeSet;
use std::net::IpAddr;
use std::sync::{Arc, mpsc};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::thread;

use chrono::DateTime;
use etherparse::InternetSlice::Ipv6;
use etherparse::NetSlice::Ipv4;
use etherparse::SlicedPacket;
use etherparse::TransportSlice::{Tcp, Udp};
use ::pcap::{Capture, Device, Linktype, Packet};

use crate::etc::log;
use crate::pacdat::{Dir, PacDat, Proto};
use crate::subnets::same_subnet;

pub struct Pcap {
    q_depth: Arc<AtomicU64>,
    packets_dropped: Arc<AtomicU64>,
    tx: Sender<PacDat>,
    rx: Receiver<PacDat>
}

impl Pcap {
    pub fn new() -> Self {
        let (tx, rx) : (Sender<PacDat>, Receiver<PacDat>) = mpsc::channel();
        Pcap{
            q_depth: Arc::new(AtomicU64::new(0)),
            packets_dropped: Arc::new(AtomicU64::new(0)),
            tx,
            rx
        }
    }

    pub fn start(&self, dev:Device) {
        let dropped_ref = self.packets_dropped.clone();
        let q_depth_ref = self.q_depth.clone();
        let tx_ref = self.tx.clone();
        let _ = thread::Builder::new()
            .name("pacmon:pcap".to_string())
            .spawn(move || Pcap::start_pcap(tx_ref, dev, q_depth_ref, dropped_ref));
    }

    fn start_pcap(tx:Sender<PacDat>, dev:Device, q_depth:Arc<AtomicU64>, dropped:Arc<AtomicU64>) {
        // note that we have immediate_mode=true in addition to non-zero buffer.
        // this seems to not konk out when we are eg making a fast transfer.
        let mut cap = Capture::from_device(dev).unwrap()
            .promisc(true).immediate_mode(true).buffer_size(1000*1000*1000).open().unwrap();
        let linktype = cap.get_datalink();

        loop {
            match cap.next_packet() {
                Ok(packet) => {
                    match Pcap::parse(packet, linktype) {
                        Some(pac_dat) => {
                            match tx.send(pac_dat) {
                                Ok(_) => q_depth.fetch_add(1, Ordering::Relaxed),
                                Err(err) => panic!("tx failed: {}", err)
                            };
                        }
                        None => {}
                    }
                }
                Err(err) => log(format!("Pcap error: {} q:{:?}", err, q_depth))
            }

            match cap.stats() {
                Ok(stats) => {
                    let all_dropped = stats.dropped + stats.if_dropped;
                    if all_dropped > 0 {
                        dropped.fetch_max(all_dropped as u64, Ordering::Relaxed);
                    }
                }
                Err(err) => panic!("{}", err)
            }
        }
    }

    pub fn packets_dropped(&self) -> u64 {
        self.packets_dropped.fetch_sub(0, Ordering::Relaxed)
    }

    pub fn decrement_and_get_q_depth(&self) -> u64 {
        self.q_depth.fetch_sub(1, Ordering::Relaxed)
    }

    pub fn rx(&self) -> &Receiver<PacDat> {
        &self.rx
    }

    fn parse(packet: Packet, linktype: Linktype) -> Option<PacDat> {
        let ts = packet.header.ts;
        let dt = DateTime::from_timestamp(ts.tv_sec.into(), (ts.tv_usec * 1000) as u32).unwrap();

        let mut pac_dat = PacDat {
            ts: dt, len: None, proto: None,
            src_addr: None, dst_addr: None,
            src_port: None, dst_port: None,
            dir: None, foreign: None, local_traffic: None
        };

        // "any" uses Linux cooked framing (SLL or SLL2), not Ethernet;
        // etherparse has no SLL2, so strip its 20-byte header and parse IP
        let sliced = match linktype {
            Linktype::LINUX_SLL => SlicedPacket::from_linux_sll(&packet),
            Linktype::LINUX_SLL2 if packet.len() >= 20 => SlicedPacket::from_ip(&packet[20..]),
            _ => SlicedPacket::from_ethernet(&packet),
        };
        match sliced {
            Ok(eth_frame) => {
                match eth_frame.net {
                    Some(Ipv4(ip_slice)) => {
                        pac_dat.src_addr = Some(V4(ip_slice.header().source_addr()));
                        pac_dat.dst_addr = Some(V4(ip_slice.header().destination_addr()));
                    }
                    Some(Ipv6(ip_slice)) => {
                        pac_dat.src_addr = Some(V6(ip_slice.header().source_addr()));
                        pac_dat.dst_addr = Some(V6(ip_slice.header().destination_addr()));
                    }
                    None => return None,
                    Some(_) => return None
                };

                match eth_frame.transport {
                    Some(Tcp(tcp_slice)) => {
                        pac_dat.proto = Some(Proto::Tcp);
                        pac_dat.src_port = Some(tcp_slice.source_port());
                        pac_dat.dst_port = Some(tcp_slice.destination_port());
                        pac_dat.len = Some(tcp_slice.payload().len() as u32);
                    }
                    Some(Udp(udp_slice)) => {
                        pac_dat.proto = Some(Proto::Udp);
                        pac_dat.src_port = Some(udp_slice.source_port());
                        pac_dat.dst_port = Some(udp_slice.destination_port());
                        pac_dat.len = Some(udp_slice.payload().len() as u32)
                    }
                    _ => return None
                }
            }
            Err(_) => return None
        }

        Some(pac_dat)
    }

    // do this later, off the pcap thread //
    pub(crate) fn get_dir_foreign(src_addr:&IpAddr, dst_addr:&IpAddr, interfaces:&BTreeSet<(IpAddr, IpAddr)>)
                                  -> Option<(Dir, bool, bool)> {
        for interface in interfaces {
            let (if_addr, mask) = interface;

            let local_traffic = same_subnet(src_addr, dst_addr, mask);

            if if_addr == src_addr {
                return Some((Dir::Out, false, local_traffic));
            }

            if if_addr == dst_addr {
                return Some((Dir::In, false, local_traffic));
            }

            if same_subnet(if_addr, src_addr, mask) {
                return Some((Dir::Out, true, local_traffic));
            }

            if same_subnet(if_addr, dst_addr, mask) {
                return Some((Dir::In, true, local_traffic));
            }
        }

        log(format!("??:{:?} >> {:?} :: {:?}", src_addr, dst_addr, interfaces));

        None
    }
}
