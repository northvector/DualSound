//! One local USB Audio Class 1 capture device, imported by usbip-win2.
//! Wire format: https://docs.kernel.org/usb/usbip_protocol.html
use anyhow::{ensure, Context, Result};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

// Full speed, fixed 48 kHz mono PCM16, one 96-byte packet per millisecond.
// Private virtual-device IDs, never advertised on a physical USB bus.
const DEVICE: &[u8] = &[
    18, 1, 0x10, 1, 0, 0, 0, 64, 0xff, 0xff, 0x53, 0x44, 0, 1, 1, 2, 3, 1,
];
#[rustfmt::skip]
const CONFIG: &[u8] = &[
    9,2,100,0,2,1,0,0x80,50,
    9,4,0,0,0,1,1,0,0, // AudioControl
    9,0x24,1,0,1,30,0,1,1,
    12,0x24,2,1,1,2,0,1,0,0,0,0, // microphone terminal
    9,0x24,3,2,1,1,0,1,0, // USB streaming terminal
    9,4,1,0,0,1,2,0,0,
    9,4,1,1,1,1,2,0,0,
    7,0x24,1,2,1,1,0,
    11,0x24,2,1,1,2,16,1,0x80,0xbb,0,
    9,5,0x81,0x0d,96,0,1,0,0, // synchronous isochronous IN
    7,0x25,1,0,0,0,0,
];

fn control(s: &[u8], alt: &mut u8) -> Option<Vec<u8>> {
    let reply = match (s[0], s[1]) {
        (0x80, 6) => match (s[3], s[2]) {
            (1, 0) => DEVICE.to_vec(),
            (2, 0) => CONFIG.to_vec(),
            (3, 0) => vec![4, 3, 9, 4],
            (3, 1..=3) => {
                let name =
                    ["Northvector", "DualSound Microphone", "DualSound01"][s[2] as usize - 1];
                let mut b = vec![2 + name.len() as u8 * 2, 3];
                b.extend(name.encode_utf16().flat_map(u16::to_le_bytes));
                b
            }
            _ => return None,
        },
        (0x80..=0x82, 0) => vec![0, 0],
        (0x80, 8) => vec![1],
        (0x81, 10) => vec![if s[4] == 1 { *alt } else { 0 }],
        (1, 11) if s[2] <= 1 => {
            if s[4] == 1 {
                *alt = s[2];
            }
            vec![]
        }
        (0, 5 | 9) | (2, 1) => vec![],
        _ => return None,
    };
    Some(reply)
}

fn word(h: &[u8], i: usize) -> u32 {
    u32::from_be_bytes(h[i..i + 4].try_into().unwrap())
}

fn import(socket: &mut TcpStream, id: &str) -> Result<()> {
    let mut req = [0; 40];
    socket.read_exact(&mut req)?;
    ensure!(
        req[..4] == [1, 17, 0x80, 3] && req[8..].split(|b| *b == 0).next() == Some(id.as_bytes()),
        "unexpected USB/IP import"
    );
    let mut reply = vec![1, 17, 0, 3, 0, 0, 0, 0];
    reply.extend_from_slice(b"/dualsound");
    reply.resize(264, 0);
    reply.extend_from_slice(&req[8..]);
    for n in [1u32, 1, 2] {
        reply.extend(n.to_be_bytes());
    }
    for pair in DEVICE[8..14].chunks_exact(2) {
        reply.extend([pair[1], pair[0]]);
    }
    reply.extend([0, 0, 0, 1, 1, 2]);
    socket.write_all(&reply)?;
    Ok(())
}

pub fn serve(
    mut socket: TcpStream,
    id: &str,
    stop: &AtomicBool,
    connected: impl FnOnce(),
    mut pcm: impl FnMut() -> [i16; 48],
) -> Result<()> {
    // On Windows, accept inherits non-blocking mode from the listener.
    socket.set_nonblocking(false)?;
    socket.set_nodelay(true)?;
    socket.set_read_timeout(Some(Duration::from_secs(2)))?;
    socket.set_write_timeout(Some(Duration::from_secs(1)))?;
    import(&mut socket, id).context("USB/IP microphone handshake failed")?;
    connected();
    socket.set_read_timeout(Some(Duration::from_millis(100)))?;
    let mut alt = 0;
    let mut next = Instant::now();
    while !stop.load(Ordering::Acquire) {
        let mut h = [0; 48];
        match socket.read(&mut h[..1]) {
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue
            }
            Ok(0) => break,
            result => {
                result?;
            }
        }
        socket.read_exact(&mut h[1..])?;
        let mut reply = [0; 48];
        reply[4..8].copy_from_slice(&h[4..8]);
        if word(&h, 0) == 2 {
            // Synchronous submissions have already completed by the time we read UNLINK.
            reply[3] = 4;
            socket.write_all(&reply)?;
            continue;
        }
        ensure!(word(&h, 0) == 1, "invalid USB/IP command");
        reply[3] = 3;
        let size = word(&h, 24) as usize;
        ensure!(size <= 65536, "oversized transfer");
        let input = word(&h, 12) == 1;
        if !input {
            socket.read_exact(&mut vec![0; size])?;
        }
        let mut data = Vec::new();
        let mut iso = Vec::new();
        let count = word(&h, 32);
        if count != 0 && count != u32::MAX {
            ensure!(
                input && word(&h, 16) == 1 && count <= 256,
                "invalid microphone transfer"
            );
            iso.resize(count as usize * 16, 0);
            socket.read_exact(&mut iso)?;
            for packet in iso.chunks_exact_mut(16) {
                if stop.load(Ordering::Acquire) {
                    return Ok(());
                }
                ensure!(
                    word(packet, 4) >= 96 && word(packet, 0) as usize + 96 <= size,
                    "invalid audio packet"
                );
                data.extend(pcm().into_iter().flat_map(i16::to_le_bytes));
                packet[8..12].copy_from_slice(&96u32.to_be_bytes());
                packet[12..].fill(0);
            }
            reply[28..36].copy_from_slice(&h[28..36]);
            let now = Instant::now();
            if now.duration_since(next) > Duration::from_millis(20) {
                next = now;
            }
            next += Duration::from_millis(count as u64);
            std::thread::sleep(next.saturating_duration_since(now));
        } else if let Some(mut bytes) = control(&h[40..], &mut alt) {
            bytes.truncate(size.min(u16::from_le_bytes([h[46], h[47]]) as usize));
            if input {
                data = bytes;
            }
        } else {
            reply[20..24].copy_from_slice(&(-32i32).to_be_bytes()); // STALL
        }
        reply[24..28].copy_from_slice(&(data.len() as u32).to_be_bytes());
        let mut response = reply.to_vec();
        response.extend(data);
        response.extend(iso);
        socket.write_all(&response)?;
    }
    Ok(())
}
