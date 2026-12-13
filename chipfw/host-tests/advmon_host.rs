//! Host test of the advertisement-monitor logic and AES/RPA resolution.
//! chipfw's src modules are no_std and ROM-free, so they compile on the host:
//!   rustc --edition 2021 --cfg host_test chipfw/host-tests/advmon_host.rs -o target/advmon_host && target/advmon_host
#[path = "../src/aes.rs"] mod aes;
#[allow(dead_code)] #[path = "../src/advmon.rs"] mod advmon;
use advmon::*;
fn rec(t: u8, addr: [u8;6], data: &[u8], rssi: i8) -> Record {
    let mut r = [0u8; REC]; r[0]=t; r[1]=0; r[2..8].copy_from_slice(&addr); r[8]=data.len() as u8; r[9..9+data.len()].copy_from_slice(data); r[40]=rssi as u8; r
}
fn main() {
    let mut m = AdvMon::new();
    // pattern: manufacturer data (0xFF) starting at 0 with 06 00 (Microsoft)
    let (st, h) = m.add(&[0x03, (-70i8) as u8, (-90i8) as u8, 2, 0, 0x01, 1, 4, 0xFF, 0, 0x06, 0x00]);
    assert_eq!(st, 0); println!("handle {h}");
    assert_eq!(m.set_filter(1), 0); assert_eq!(m.set_filter(1), 0x0C);
    let a=[1,2,3,4,5,6]; let b=[9,9,9,9,9,9];
    let ms = [0x02,0x01,0x06, 0x05,0xFF,0x06,0x00,0x03,0x01];
    let other = [0x02,0x01,0x06, 0x03,0x03,0x0D,0x18];
    let mut ev = Queue::<DeviceEvent,8>::new();
    assert!(!m.on_report(&rec(0,a,&ms,-80), &mut ev)); assert_eq!(ev.n,0); // below high: not started
    assert!(m.on_report(&rec(0,a,&ms,-60), &mut ev)); assert_eq!(ev.n,1);
    assert_eq!(ev.items[0].unwrap().state,1);
    assert!(!m.on_report(&rec(0,b,&other,-40), &mut ev)); // no match, filtered
    assert!(m.on_report(&rec(4,a,&[],-60), &mut ev)); // scan rsp of monitored dev
    let mut ev = Queue::new(); let mut rep = Queue::new();
    for _ in 0..19 { m.on_tick(&mut ev, &mut rep); } assert_eq!(ev.n,0);
    m.on_tick(&mut ev, &mut rep); assert_eq!(ev.n,1); assert_eq!(ev.items[0].unwrap().state,0); // unseen 2 s
    // UUID 16-bit 0x180D
    let (st,h2)=m.add(&[0x03, (-100i8) as u8, (-110i8) as u8, 1, 5, 0x02, 1, 0x0D,0x18]); assert_eq!(st,0); assert_ne!(h,h2);
    let mut ev = Queue::new();
    assert!(!m.on_report(&rec(0,b,&other,-50), &mut ev)); // sampled: not forwarded directly
    assert_eq!(ev.n,1);
    let mut ev = Queue::new(); let mut rep = Queue::new();
    m.on_report(&rec(0,b,&other,-60), &mut ev);
    for _ in 0..5 { m.on_tick(&mut ev,&mut rep); }
    assert_eq!(rep.n,1); println!("avg rssi {}", rep.items[0].unwrap()[40] as i8);
    // addr monitor + filter off forwards everything
    assert_eq!(m.set_filter(0),0);
    let mut ev = Queue::new();
    assert!(m.on_report(&rec(0,[7;6],&[],-99), &mut ev));
    // irk
    let irk_be = [0xec,0x02,0x34,0xa3,0x57,0xc8,0xad,0x05,0x34,0x10,0x10,0xa6,0x0a,0x39,0x7d,0x9b];
    let mut p = vec![0x03, (-100i8) as u8, (-127i8) as u8, 1, 0, 0x03]; p.extend(irk_be.iter().rev());
    let (st,_)=m.add(&p); assert_eq!(st,0);
    let mut r = rec(0,[0xaa,0xfb,0x0d,0x94,0x81,0x70],&[],-30); r[1]=1;
    let mut ev = Queue::new(); m.on_report(&r,&mut ev); assert_eq!(ev.n,1);
    assert_eq!(m.cancel(h2),0); assert_eq!(m.cancel(h2),2);
    // capacity
    let mut n=0; while m.add(&[0x03,0,0,1,0,0x04,0,1,2,3,4,5,6]).0==0 { n+=1; } println!("extra monitors {n}");
    println!("all ok, size AdvMon = {}", core::mem::size_of::<AdvMon>());
}
