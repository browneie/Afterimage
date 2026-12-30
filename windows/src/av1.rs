//! AV1 as MP4 stores it: one picture's units each say how long they are, and the ones that only mark time or fill space are left out.
use anyhow::{Context, Result, ensure};

const SEQUENCE: u8 = 1;
const TIME: u8 = 2;
const FRAME_HEADER: u8 = 3;
const FRAME: u8 = 6;
const PADDING: u8 = 15;

/// A length with 7 bits in each byte, and how many bytes it took.
fn length(d: &[u8]) -> Option<(usize, usize)> {
    let mut value = 0u64;
    for (i, b) in d.iter().take(8).enumerate() {
        value |= ((b & 0x7F) as u64) << (i * 7);
        if b & 0x80 == 0 {
            return Some((usize::try_from(value).ok()?, i + 1));
        }
    }
    None
}

fn put_length(out: &mut Vec<u8>, mut n: usize) {
    while n > 0x7F {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

/// One encoded picture for the file, and whether it's a keyframe. Fills in `sequence` the first time it's seen.
pub fn to_mp4(raw: &[u8], sequence: &mut Vec<u8>) -> (Vec<u8>, bool) {
    let (mut out, mut key, mut seen) = (Vec::with_capacity(raw.len() + 8), false, false);
    // Encoders can give their header as the file's own box, where the units start after 4 bytes.
    let mut d = if raw.len() > 4 && raw[0] == 0x81 { &raw[4..] } else { raw };
    while let Some(&head) = d.first() {
        let kind = head >> 3 & 0xF;
        let start = if head & 4 != 0 { 2 } else { 1 };
        if d.len() < start {
            break;
        }
        let (size, took) = if head & 2 != 0 {
            let Some(l) = length(&d[start..]) else { break };
            l
        } else {
            (d.len() - start, 0)
        };
        let Some(body) = d[start + took..].get(..size) else { break };
        let at = out.len();
        if kind != TIME && kind != PADDING {
            out.push(head | 2);
            out.extend_from_slice(&d[1..start]);
            put_length(&mut out, size);
            out.extend_from_slice(body);
        }
        if kind == SEQUENCE && sequence.is_empty() {
            *sequence = out[at..].to_vec();
        }
        if matches!(kind, FRAME | FRAME_HEADER) && !seen && size > 0 {
            seen = true;
            // It doesn't show an earlier picture again, and its kind is 0.
            key = body[0] & 0xE0 == 0;
        }
        d = &d[start + took + size..];
    }
    (out, key)
}

struct Bits<'a>(&'a [u8], usize);

impl Bits<'_> {
    fn get(&mut self, n: usize) -> u32 {
        (0..n).fold(0, |v, _| {
            let bit = self.0.get(self.1 / 8).map_or(0, |b| b >> (7 - self.1 % 8) & 1);
            self.1 += 1;
            v << 1 | bit as u32
        })
    }

    fn on(&mut self) -> bool {
        self.get(1) == 1
    }
}

/// What the `av1C` box holds, read out of the sequence header as the AV1 standard's section 5.5 orders it.
pub fn config(sequence: &[u8]) -> Result<Vec<u8>> {
    ensure!(sequence.len() > 3, "The encoder's header is too short.");
    let start = if sequence[0] & 4 != 0 { 2 } else { 1 };
    let (_, took) = length(&sequence[start..]).context("The encoder's header is damaged.")?;
    let mut b = Bits(&sequence[start + took..], 0);
    let profile = b.get(3);
    b.get(1);
    let reduced = b.on();
    let (mut level, mut tier) = (0, 0);
    if reduced {
        level = b.get(5);
    } else {
        let (mut model, mut delay) = (false, 0);
        if b.on() {
            b.get(64);
            if b.on() {
                let zeros = (0..32).take_while(|_| !b.on()).count();
                b.get(zeros % 32);
            }
            model = b.on();
            if model {
                delay = b.get(5) as usize + 1;
                b.get(42);
            }
        }
        let first_shown = b.on();
        for i in 0..b.get(5) + 1 {
            b.get(12);
            let l = b.get(5);
            let t = if l > 7 { b.get(1) } else { 0 };
            if i == 0 {
                (level, tier) = (l, t);
            }
            if model && b.on() {
                b.get(delay * 2 + 1);
            }
            if first_shown && b.on() {
                b.get(4);
            }
        }
    }
    let (w, h) = (b.get(4) as usize + 1, b.get(4) as usize + 1);
    b.get(w + h);
    if !reduced && b.on() {
        b.get(7);
    }
    b.get(3);
    if !reduced {
        b.get(4);
        let order = b.on();
        if order {
            b.get(2);
        }
        let screen = if b.on() { 2 } else { b.get(1) };
        if screen > 0 && !b.on() {
            b.get(1);
        }
        if order {
            b.get(3);
        }
    }
    b.get(3);
    let deep = b.get(1);
    let twelve = if profile == 2 && deep == 1 { b.get(1) } else { 0 };
    let gray = if profile == 1 { 0 } else { b.get(1) };
    let colors = if b.on() { (b.get(8), b.get(8), b.get(8)) } else { (2, 2, 2) };
    let (mut half_x, mut half_y, mut place) = (1, 1, 0);
    if gray == 0 {
        if colors == (1, 13, 0) {
            (half_x, half_y) = (0, 0);
        } else {
            b.get(1);
            (half_x, half_y) = match profile {
                0 => (1, 1),
                1 => (0, 0),
                _ if twelve == 1 => {
                    let x = b.get(1);
                    (x, if x == 1 { b.get(1) } else { 0 })
                }
                _ => (1, 0),
            };
            if (half_x, half_y) == (1, 1) {
                place = b.get(2);
            }
        }
    }
    let bits = tier << 7 | deep << 6 | twelve << 5 | gray << 4 | half_x << 3 | half_y << 2 | place;
    Ok([&[0x81, (profile << 5 | level) as u8, bits as u8, 0], sequence].concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_get_lengths_and_marks_are_left_out() {
        // A time mark, a sequence header, and a keyframe that doesn't say how long it is.
        let raw = [0x12, 0, 0x0A, 2, 7, 8, 0x30, 0x10, 5];
        let mut sequence = Vec::new();
        let (data, key) = to_mp4(&raw, &mut sequence);
        assert_eq!((data.as_slice(), key), (&[0x0A, 2, 7, 8, 0x32, 2, 0x10, 5][..], true));
        assert_eq!(sequence, [0x0A, 2, 7, 8]);
        // Done twice it stays the same, and a picture that depends on others is no keyframe.
        assert_eq!(to_mp4(&data, &mut sequence).0, data);
        assert!(!to_mp4(&[0x32, 2, 0x30, 5], &mut sequence).1);
        // Cut short: nothing instead of rubbish.
        assert!(to_mp4(&[0x32, 200, 1], &mut sequence).0.is_empty() && to_mp4(&[0x36], &mut sequence).0.is_empty());
        assert!(config(&[]).is_err());
        let long = [&[0x32, 0xAC, 2][..], &[0; 300]].concat();
        assert_eq!(to_mp4(&long, &mut sequence).0, long);
    }
}
