//! Minimal RFB (VNC) 3.8 screenshot client for headless-GL screendumps.
//!
//! Why: under `-display egl-headless,gl=on` + a VirGL device the guest
//! scanout is `SCANOUT_TEXTURE`, so QMP `screendump` fails with
//! "no surface". egl-headless still blits every guest flush into the
//! console pixman (shadow) surface and notifies 2D listeners, so a VNC
//! server started alongside (`-vnc 127.0.0.1:<port>`) sees real pixels.
//! This client captures one full frame per short-lived connection and
//! writes it as PNG (stored-deflate encoder, std-only — no new crates;
//! `Cargo.toml` carries only serde/serde_json/sysinfo).
//!
//! Protocol subset (deliberately tiny): RFB 3.8 handshake, security
//! `None` only (the supervisor never sets a VNC password and binds
//! loopback), `SetPixelFormat` 32bpp truecolour, `SetEncodings` Raw
//! only, one non-incremental `FramebufferUpdateRequest` (full frame —
//! also the documented mitigation for stale pixels after virtio-gpu
//! page flips), Raw rectangle assembly. `LastRect` is accepted as a
//! terminator; every other encoding is an error. All reads carry a
//! per-read timeout plus an overall deadline; any failure is a plain
//! `Err(String)` the supervisor logs and falls back from.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// RFB encoding: Raw pixels (the only one we advertise).
const ENCODING_RAW: i32 = 0;
/// RFB pseudo-encoding sent as the last rectangle when requested
/// (we never request it, but accept it as a terminator if present).
const ENCODING_LAST_RECT: i32 = -224;

/// ServerInitialisation fields the capture depends on.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerInit {
    pub width: u16,
    pub height: u16,
    pub name: String,
}

/// One captured frame, RGB8 (`width * height * 3` bytes, row-major).
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub width: u16,
    pub height: u16,
    pub rgb: Vec<u8>,
}

/// One FramebufferUpdate rectangle header.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub encoding: i32,
}

/// Parse a ServerInitialisation blob: width/height (u16 BE),
/// 16-byte pixel format, name length (u32 BE), then the name.
pub fn parse_server_initialisation(bytes: &[u8]) -> Result<ServerInit, String> {
    if bytes.len() < 24 {
        return Err(format!(
            "truncated ServerInitialisation ({} bytes, need >= 24)",
            bytes.len()
        ));
    }
    let width = u16::from_be_bytes([bytes[0], bytes[1]]);
    let height = u16::from_be_bytes([bytes[2], bytes[3]]);
    if width == 0 || height == 0 {
        return Err(format!(
            "ServerInitialisation has zero size {width}x{height}"
        ));
    }
    let name_len = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]) as usize;
    if bytes.len() < 24 + name_len {
        return Err(format!(
            "truncated server name ({} bytes available, name is {name_len})",
            bytes.len() - 24
        ));
    }
    Ok(ServerInit {
        width,
        height,
        name: String::from_utf8_lossy(&bytes[24..24 + name_len]).into_owned(),
    })
}

/// Pick the security type to use from the server's list: `None` (1)
/// only — the supervisor's VNC listener is passwordless loopback.
pub fn select_security(types: &[u8]) -> Result<u8, String> {
    if types.contains(&1) {
        Ok(1)
    } else {
        Err(format!(
            "server security types {types:?} do not offer None (1)"
        ))
    }
}

/// SetPixelFormat for the format rectangle assembly assumes:
/// 32bpp, depth 24, little-endian wire order, truecolour,
/// red/green/blue max 255 at shifts 16/8/0 — i.e. each wire pixel is
/// `[blue, green, red, unused]`.
pub fn set_pixel_format_message() -> [u8; 20] {
    [
        0, // message type: SetPixelFormat
        0, 0, 0,  // padding
        32, // bits-per-pixel
        24, // depth
        0,  // big-endian flag: little-endian
        1,  // true-colour flag
        0, 255, // red-max
        0, 255, // green-max
        0, 255, // blue-max
        16,  // red-shift
        8,   // green-shift
        0,   // blue-shift
        0, 0, 0, // padding
    ]
}

/// SetEncodings advertising Raw only.
pub fn set_encodings_message() -> [u8; 8] {
    let mut msg = [0u8; 8];
    msg[0] = 2; // message type: SetEncodings
    msg[3] = 1; // number of encodings (u16 BE) = 1
                // msg[4..8] = encoding 0 (Raw, i32 BE) — already zero.
    msg
}

/// FramebufferUpdateRequest: non-incremental (incremental = 0), full
/// frame. Non-incremental makes the server resend every pixel, which
/// heals stale rectangles after virtio-gpu page flips.
pub fn framebuffer_update_request_message(width: u16, height: u16) -> [u8; 10] {
    let mut msg = [0u8; 10];
    msg[0] = 3; // message type: FramebufferUpdateRequest
                // msg[1] = incremental = 0 (non-incremental)
    msg[6..8].copy_from_slice(&width.to_be_bytes());
    msg[8..10].copy_from_slice(&height.to_be_bytes());
    msg
}

/// Parse one 12-byte rectangle header from a FramebufferUpdate.
pub fn parse_rect_header(bytes: &[u8]) -> Result<Rect, String> {
    if bytes.len() < 12 {
        return Err(format!(
            "truncated rectangle header ({} bytes, need 12)",
            bytes.len()
        ));
    }
    Ok(Rect {
        x: u16::from_be_bytes([bytes[0], bytes[1]]),
        y: u16::from_be_bytes([bytes[2], bytes[3]]),
        w: u16::from_be_bytes([bytes[4], bytes[5]]),
        h: u16::from_be_bytes([bytes[6], bytes[7]]),
        encoding: i32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
    })
}

/// Blit one Raw rectangle (wire `[blue, green, red, unused]` per
/// pixel, per `set_pixel_format_message`) into an RGB8 framebuffer.
/// Bounds- and length-checked: an out-of-frame or truncated rectangle
/// is an error, never a partial write past the expected pixel count.
pub fn apply_raw_rect(
    fb: &mut [u8],
    frame_width: u16,
    frame_height: u16,
    rect: &Rect,
    pixels: &[u8],
) -> Result<(), String> {
    let fw = frame_width as usize;
    let fh = frame_height as usize;
    if fw == 0 || fh == 0 || fb.len() != fw * fh * 3 {
        return Err("framebuffer size does not match frame dimensions".to_string());
    }
    let (x, y, w, h) = (
        rect.x as usize,
        rect.y as usize,
        rect.w as usize,
        rect.h as usize,
    );
    if x + w > fw || y + h > fh {
        return Err(format!(
            "rectangle ({x},{y} {w}x{h}) exceeds frame {fw}x{fh}"
        ));
    }
    if pixels.len() != w * h * 4 {
        return Err(format!(
            "Raw rectangle has {} pixel bytes, expected {}",
            pixels.len(),
            w * h * 4
        ));
    }
    for row in 0..h {
        let src = row * w * 4;
        let dst = ((y + row) * fw + x) * 3;
        for col in 0..w {
            let s = src + col * 4;
            let d = dst + col * 3;
            fb[d] = pixels[s + 2]; // red
            fb[d + 1] = pixels[s + 1]; // green
            fb[d + 2] = pixels[s]; // blue
        }
    }
    Ok(())
}

/// Assemble one FramebufferUpdate body (`nrects` rectangles) from
/// `reader` into `fb`. Raw rectangles are applied; `LastRect`
/// terminates early; any other encoding (e.g. CopyRect, whose source
/// rectangle we never advertised support for) is an error. The
/// deadline is checked between rectangles.
pub fn assemble_update<R: Read>(
    reader: &mut R,
    fb: &mut [u8],
    width: u16,
    height: u16,
    nrects: u16,
    deadline: Instant,
) -> Result<(), String> {
    for _ in 0..nrects {
        if Instant::now() >= deadline {
            return Err("VNC frame deadline exceeded".to_string());
        }
        let mut hdr = [0u8; 12];
        reader
            .read_exact(&mut hdr)
            .map_err(|e| format!("reading VNC rectangle header: {e}"))?;
        let rect = parse_rect_header(&hdr)?;
        match rect.encoding {
            ENCODING_RAW => {
                let npix = (rect.w as usize)
                    .checked_mul(rect.h as usize)
                    .ok_or("VNC rectangle size overflow")?;
                let nbytes = npix.checked_mul(4).ok_or("VNC rectangle size overflow")?;
                let mut pixels = vec![0u8; nbytes];
                reader
                    .read_exact(&mut pixels)
                    .map_err(|e| format!("reading VNC Raw pixels: {e}"))?;
                apply_raw_rect(fb, width, height, &rect, &pixels)?;
            }
            ENCODING_LAST_RECT => break,
            other => {
                return Err(format!(
                    "unsupported RFB encoding {other} (only Raw was advertised)"
                ));
            }
        }
    }
    Ok(())
}

/// CRC-32 (IEEE, reflected `0xEDB88320`) update step. `state` is the
/// running (still-inverted) CRC: start at `0xFFFF_FFFF`, finish by
/// inverting. Bitwise (no table): ~2.4 MiB of chunk data per frame
/// keeps this well under a millisecond-scale cost at opt-level 2.
fn crc32_update(state: u32, data: &[u8]) -> u32 {
    let mut crc = state;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320u32
            } else {
                crc >> 1
            };
        }
    }
    crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn png_chunk(out: &mut Vec<u8>, ty: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(ty);
    out.extend_from_slice(data);
    // CRC covers type + data; compute without concatenating.
    let crc = crc32_update(crc32_update(0xFFFF_FFFF, ty), data);
    out.extend_from_slice(&(!crc).to_be_bytes());
}

/// Encode RGB8 as PNG using zlib *stored* (uncompressed) deflate
/// blocks: no compression library needed, output is deterministic
/// (byte-identical frames hash identically, which the frame-hash
/// tooling relies on) at the cost of raw-sized files (~2.4 MiB for
/// 1024x768). Filter type 0 on every scanline.
pub fn encode_png_rgb(width: u16, height: u16, rgb: &[u8]) -> Result<Vec<u8>, String> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 {
        return Err("cannot PNG-encode a zero-size frame".to_string());
    }
    if rgb.len() != w * h * 3 {
        return Err(format!(
            "RGB buffer has {} bytes, expected {} for {w}x{h}",
            rgb.len(),
            w * h * 3
        ));
    }
    // Filtered scanlines: filter byte 0 + row pixels.
    let row = 1 + w * 3;
    let mut filtered = vec![0u8; row * h];
    for y in 0..h {
        filtered[y * row + 1..y * row + 1 + w * 3]
            .copy_from_slice(&rgb[y * w * 3..y * w * 3 + w * 3]);
    }
    // zlib stream: 0x78 0x01 + stored blocks (<= 65535 B) + Adler-32.
    let nblocks = (filtered.len() + 65534) / 65535;
    let mut zlib = Vec::with_capacity(filtered.len() + 6 + nblocks * 5);
    zlib.extend_from_slice(&[0x78, 0x01]);
    for (i, chunk) in filtered.chunks(65535).enumerate() {
        zlib.push(if i + 1 == nblocks { 1 } else { 0 });
        let len = chunk.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(chunk);
    }
    zlib.extend_from_slice(&adler32(&filtered).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(height as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit RGB, no interlace
    png_chunk(&mut png, b"IHDR", &ihdr);
    png_chunk(&mut png, b"IDAT", &zlib);
    png_chunk(&mut png, b"IEND", &[]);
    Ok(png)
}

fn read_exact(stream: &mut TcpStream, buf: &mut [u8], what: &str) -> Result<(), String> {
    stream.read_exact(buf).map_err(|e| format!("{what}: {e}"))
}

/// Read a length-prefixed RFB failure reason (u32 BE + bytes),
/// capped so a hostile/buggy peer cannot force a huge allocation.
fn read_reason(stream: &mut TcpStream) -> String {
    let mut lenb = [0u8; 4];
    if stream.read_exact(&mut lenb).is_err() {
        return "(unreadable reason)".to_string();
    }
    let len = u32::from_be_bytes(lenb).min(4096) as usize;
    let mut buf = vec![0u8; len];
    if stream.read_exact(&mut buf).is_err() {
        return "(truncated reason)".to_string();
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Capture one full frame from the VNC server on 127.0.0.1:`port`.
/// Short-lived connection per call (mirrors the supervisor's
/// per-operation QMP pattern): connect (2 s) -> RFB 3.8 handshake
/// (security None) -> SetPixelFormat/SetEncodings -> one
/// non-incremental FramebufferUpdateRequest -> Raw assembly.
/// Bounded by a 2 s per-read timeout and a 10 s overall deadline.
pub fn capture_frame(port: u16) -> Result<Frame, String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
        .map_err(|e| format!("VNC connect 127.0.0.1:{port}: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_nodelay(true);

    // Protocol version exchange: server greeting, then ours (3.8).
    let mut greeting = [0u8; 12];
    read_exact(&mut stream, &mut greeting, "reading VNC greeting")?;
    if !greeting.starts_with(b"RFB ") {
        return Err(format!(
            "unexpected VNC greeting {:?}",
            String::from_utf8_lossy(&greeting)
        ));
    }
    stream
        .write_all(b"RFB 003.008\n")
        .map_err(|e| format!("writing VNC version: {e}"))?;

    // Security types -> pick None -> SecurityResult.
    let mut count = [0u8; 1];
    read_exact(&mut stream, &mut count, "reading VNC security types")?;
    if count[0] == 0 {
        return Err(format!(
            "VNC security failure: {}",
            read_reason(&mut stream)
        ));
    }
    let mut types = vec![0u8; count[0] as usize];
    read_exact(&mut stream, &mut types, "reading VNC security list")?;
    let chosen = select_security(&types)?;
    stream
        .write_all(&[chosen])
        .map_err(|e| format!("writing VNC security choice: {e}"))?;
    let mut result = [0u8; 4];
    read_exact(&mut stream, &mut result, "reading VNC security result")?;
    if u32::from_be_bytes(result) != 0 {
        return Err(format!(
            "VNC security rejected: {}",
            read_reason(&mut stream)
        ));
    }

    // ClientInitialisation: shared = 0 (exclusive — this per-dump
    // client is the only intended consumer; a stray viewer must not
    // hold the connection or inject input during capture).
    stream
        .write_all(&[0])
        .map_err(|e| format!("writing VNC ClientInitialisation: {e}"))?;

    // ServerInitialisation.
    let mut head = [0u8; 24];
    read_exact(&mut stream, &mut head, "reading VNC ServerInitialisation")?;
    let name_len = u32::from_be_bytes([head[20], head[21], head[22], head[23]]) as usize;
    if name_len > 4096 {
        return Err(format!("implausible VNC server name length {name_len}"));
    }
    let mut init_bytes = head.to_vec();
    let mut name = vec![0u8; name_len];
    read_exact(&mut stream, &mut name, "reading VNC server name")?;
    init_bytes.extend_from_slice(&name);
    let init = parse_server_initialisation(&init_bytes)?;
    let npix = (init.width as usize)
        .checked_mul(init.height as usize)
        .filter(|n| *n <= 64_000_000)
        .ok_or("implausible VNC framebuffer size")?;
    let mut fb = vec![0u8; npix * 3];

    stream
        .write_all(&set_pixel_format_message())
        .map_err(|e| format!("writing VNC SetPixelFormat: {e}"))?;
    stream
        .write_all(&set_encodings_message())
        .map_err(|e| format!("writing VNC SetEncodings: {e}"))?;
    stream
        .write_all(&framebuffer_update_request_message(init.width, init.height))
        .map_err(|e| format!("writing VNC FramebufferUpdateRequest: {e}"))?;

    // Server messages until the FramebufferUpdate arrives; Bell and
    // ServerCutText are skipped, SetColourMapEntries discarded.
    loop {
        if Instant::now() >= deadline {
            return Err("VNC capture deadline exceeded".to_string());
        }
        let mut ty = [0u8; 1];
        read_exact(&mut stream, &mut ty, "reading VNC server message")?;
        match ty[0] {
            0 => {
                let mut hdr = [0u8; 3]; // padding + nrects (u16 BE)
                read_exact(&mut stream, &mut hdr, "reading VNC update header")?;
                let nrects = u16::from_be_bytes([hdr[1], hdr[2]]);
                assemble_update(
                    &mut stream,
                    &mut fb,
                    init.width,
                    init.height,
                    nrects,
                    deadline,
                )?;
                return Ok(Frame {
                    width: init.width,
                    height: init.height,
                    rgb: fb,
                });
            }
            1 => {
                // SetColourMapEntries: pad + first(u16) + count(u16) + count*6.
                let mut hdr = [0u8; 5];
                read_exact(&mut stream, &mut hdr, "reading VNC colour-map header")?;
                let n = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
                let mut discard = vec![0u8; n * 6];
                read_exact(&mut stream, &mut discard, "reading VNC colour-map")?;
            }
            2 => {
                let mut pad = [0u8; 2]; // Bell
                read_exact(&mut stream, &mut pad, "reading VNC Bell")?;
            }
            3 => {
                // ServerCutText: pad + length(u32) + bytes.
                let mut hdr = [0u8; 7];
                read_exact(&mut stream, &mut hdr, "reading VNC cut-text header")?;
                let len = u32::from_be_bytes([hdr[3], hdr[4], hdr[5], hdr[6]]);
                if len > 1_000_000 {
                    return Err(format!("implausible VNC ServerCutText length {len}"));
                }
                let mut discard = vec![0u8; len as usize];
                read_exact(&mut stream, &mut discard, "reading VNC cut text")?;
            }
            other => return Err(format!("unexpected VNC server message type {other}")),
        }
    }
}

/// Capture one frame and PNG-encode it (the supervisor's file form).
pub fn capture_png(port: u16) -> Result<Vec<u8>, String> {
    let frame = capture_frame(port)?;
    encode_png_rgb(frame.width, frame.height, &frame.rgb)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn server_initialisation_parses() {
        let mut bytes = vec![0u8; 24];
        bytes[0..2].copy_from_slice(&1024u16.to_be_bytes());
        bytes[2..4].copy_from_slice(&768u16.to_be_bytes());
        // Pixel format (16 bytes) at 4..20: leave zeroed; we only
        // validate geometry + name.
        bytes[20..24].copy_from_slice(&4u32.to_be_bytes());
        bytes.extend_from_slice(b"QEMU");
        let init = parse_server_initialisation(&bytes).unwrap();
        assert_eq!(init.width, 1024);
        assert_eq!(init.height, 768);
        assert_eq!(init.name, "QEMU");
        assert!(parse_server_initialisation(&bytes[..10]).is_err());
        assert!(parse_server_initialisation(&bytes[..26]).is_err());
    }

    #[test]
    fn security_selection_requires_none() {
        assert_eq!(select_security(&[1]).unwrap(), 1);
        assert_eq!(select_security(&[2, 1]).unwrap(), 1);
        assert!(select_security(&[2]).is_err(), "VNC-auth only must reject");
        assert!(select_security(&[]).is_err());
    }

    #[test]
    fn control_messages_have_expected_shape() {
        let pf = set_pixel_format_message();
        assert_eq!(pf.len(), 20);
        assert_eq!(pf[0], 0, "SetPixelFormat type");
        assert_eq!(pf[4], 32, "32bpp");
        assert_eq!(pf[7], 1, "truecolour");
        assert_eq!(pf[14], 16, "red shift");
        assert_eq!(pf[15], 8, "green shift");
        assert_eq!(pf[16], 0, "blue shift");

        let enc = set_encodings_message();
        assert_eq!(enc, [2, 0, 0, 1, 0, 0, 0, 0], "Raw only");

        let req = framebuffer_update_request_message(1024, 768);
        assert_eq!(req[0], 3, "FramebufferUpdateRequest type");
        assert_eq!(req[1], 0, "non-incremental");
        assert_eq!(&req[2..4], &[0, 0], "x=0");
        assert_eq!(&req[4..6], &[0, 0], "y=0");
        assert_eq!(&req[6..8], &1024u16.to_be_bytes());
        assert_eq!(&req[8..10], &768u16.to_be_bytes());
    }

    #[test]
    fn raw_rect_assembles_bgrx_to_rgb() {
        // 2x2 frame; one 1x2 rect at (1,0) with wire [B,G,R,X].
        let mut fb = vec![0u8; 2 * 2 * 3];
        let rect = Rect {
            x: 1,
            y: 0,
            w: 1,
            h: 2,
            encoding: 0,
        };
        let pixels = [10, 20, 30, 255, 40, 50, 60, 255];
        apply_raw_rect(&mut fb, 2, 2, &rect, &pixels).unwrap();
        // Pixel (1,0): R=30,G=20,B=10 at offset (0*2+1)*3.
        assert_eq!(&fb[3..6], &[30, 20, 10]);
        // Pixel (1,1): offset (1*2+1)*3 = 9.
        assert_eq!(&fb[9..12], &[60, 50, 40]);
        // Rest untouched.
        assert_eq!(&fb[0..3], &[0, 0, 0]);
        assert_eq!(&fb[6..9], &[0, 0, 0]);
    }

    #[test]
    fn raw_rect_rejects_out_of_bounds_and_truncation() {
        let mut fb = vec![0u8; 2 * 2 * 3];
        let oob = Rect {
            x: 1,
            y: 0,
            w: 2,
            h: 1,
            encoding: 0,
        };
        assert!(apply_raw_rect(&mut fb, 2, 2, &oob, &[0u8; 8]).is_err());
        let ok = Rect {
            x: 0,
            y: 0,
            w: 2,
            h: 1,
            encoding: 0,
        };
        assert!(apply_raw_rect(&mut fb, 2, 2, &ok, &[0u8; 4]).is_err());
    }

    #[test]
    fn update_assembly_raw_lastrect_and_copyrect_rejection() {
        // One Raw 1x1 rect, then a LastRect terminator.
        let mut stream = Cursor::new(vec![
            0, 0, // x=0
            0, 0, // y=0
            0, 1, // w=1
            0, 1, // h=1
            0, 0, 0, 0, // encoding Raw
            10, 20, 30, 255, // [B,G,R,X]
            0, 0, // LastRect header x (ignored)
            0, 0, // y
            0, 0, // w
            0, 0, // h
            0xFF, 0xFF, 0xFF, 0x20, // encoding -224 (LastRect)
        ]);
        let mut fb = vec![0u8; 1 * 1 * 3];
        assemble_update(
            &mut stream,
            &mut fb,
            1,
            1,
            2,
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(fb, vec![30, 20, 10]);

        // CopyRect (encoding 1) was never advertised: must reject.
        let mut stream = Cursor::new(vec![0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 1]);
        let mut fb = vec![0u8; 3];
        let err = assemble_update(
            &mut stream,
            &mut fb,
            1,
            1,
            1,
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(err.contains("unsupported RFB encoding 1"), "err: {err}");
    }

    #[test]
    fn png_encoding_is_structurally_valid() {
        // 2x1 RGB frame: red, green.
        let rgb = [255, 0, 0, 0, 255, 0];
        let png = encode_png_rgb(2, 1, &rgb).unwrap();
        assert_eq!(
            &png[0..8],
            &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A],
            "PNG signature"
        );
        // Walk the chunks: lengths must tile the file exactly, CRCs
        // must validate (recomputed here independently), IDAT must
        // start with a zlib stored stream for filter-0 scanlines.
        let mut off = 8usize;
        let mut saw_idat = false;
        while off < png.len() {
            let len =
                u32::from_be_bytes([png[off], png[off + 1], png[off + 2], png[off + 3]]) as usize;
            let ty = &png[off + 4..off + 8];
            let data = &png[off + 8..off + 8 + len];
            let crc_stored = u32::from_be_bytes([
                png[off + 8 + len],
                png[off + 9 + len],
                png[off + 10 + len],
                png[off + 11 + len],
            ]);
            let mut crc_input = ty.to_vec();
            crc_input.extend_from_slice(data);
            // Independent bitwise CRC-32 (same polynomial, fresh code).
            let mut crc = 0xFFFF_FFFFu32;
            for &b in &crc_input {
                crc ^= b as u32;
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        (crc >> 1) ^ 0xEDB8_8320u32
                    } else {
                        crc >> 1
                    };
                }
            }
            assert_eq!(crc_stored, !crc, "chunk CRC for {ty:?}");
            match ty {
                b"IHDR" => {
                    assert_eq!(len, 13);
                    assert_eq!(&data[0..4], &2u32.to_be_bytes());
                    assert_eq!(&data[4..8], &1u32.to_be_bytes());
                    assert_eq!(data[8], 8, "bit depth");
                    assert_eq!(data[9], 2, "RGB colour type");
                }
                b"IDAT" => {
                    saw_idat = true;
                    assert_eq!(&data[0..2], &[0x78, 0x01], "zlib header");
                    assert_eq!(data[2], 1, "single final stored block");
                    let blen = u16::from_le_bytes([data[3], data[4]]);
                    assert_eq!(blen as usize, 7, "1 filter byte + 2 RGB pixels");
                    // Layout: [0..2] zlib header, [2] final-block
                    // flag, [3..5] LEN, [5..7] NLEN, [7..14] the
                    // filter-0 scanline, [14..18] Adler-32.
                    assert_eq!(&data[7..14], &[0, 255, 0, 0, 0, 255, 0]);
                    let adler_stored = u32::from_be_bytes([data[14], data[15], data[16], data[17]]);
                    assert_eq!(adler_stored, adler32(&[0, 255, 0, 0, 0, 255, 0]));
                }
                b"IEND" => assert_eq!(len, 0),
                _ => panic!("unexpected chunk {ty:?}"),
            }
            off += 12 + len;
        }
        assert_eq!(off, png.len(), "chunks tile the file exactly");
        assert!(saw_idat);
        assert!(encode_png_rgb(2, 1, &[0u8; 3]).is_err());
    }
}
