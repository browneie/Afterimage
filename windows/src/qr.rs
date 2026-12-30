use anyhow::{Result, ensure};

const N: usize = 33;
const DATA: usize = 80;
const CHECK: usize = 20;

/// A QR code of 33 by 33, dark where true. Always version 4 with the least error correction, which has room for 78
/// characters: enough for the phone page's address, so none of the standard's other sizes are here.
pub fn make(text: &str) -> Result<[[bool; N]; N]> {
    ensure!(text.len() <= 78, "That's too long for a QR code.");
    let mut bits = Vec::new();
    let mut put = |v: usize, n: usize| bits.extend((0..n).rev().map(|i| v >> i & 1 == 1));
    put(4, 4);
    put(text.len(), 8);
    text.bytes().for_each(|b| put(b as usize, 8));
    bits.resize((bits.len() + 4).min(DATA * 8).next_multiple_of(8), false);
    let mut code: Vec<u8> = bits.chunks(8).map(|c| c.iter().fold(0, |v, b| v << 1 | *b as u8)).collect();
    code.extend([0xEC, 0x11].iter().cycle().take(DATA - code.len()));

    // Reed-Solomon check bytes.
    let multiply = |mut a: u32, mut b: u32| {
        let mut r = 0;
        while b > 0 {
            if b & 1 != 0 {
                r ^= a;
            }
            a <<= 1;
            if a & 256 != 0 {
                a ^= 0x11D;
            }
            b >>= 1;
        }
        r
    };
    let (mut generator, mut root) = (vec![1u32], 1);
    for _ in 0..CHECK {
        let mut next = vec![0; generator.len() + 1];
        for (j, g) in generator.iter().enumerate() {
            next[j] ^= g;
            next[j + 1] ^= multiply(*g, root);
        }
        (generator, root) = (next, multiply(root, 2));
    }
    let mut rest = [0u32; CHECK + 1];
    for b in &code {
        let f = *b as u32 ^ rest[0];
        for j in 0..CHECK {
            rest[j] = rest[j + 1] ^ multiply(generator[j + 1], f);
        }
    }
    code.extend(rest[..CHECK].iter().map(|r| *r as u8));

    let (mut m, mut used) = ([[false; N]; N], [[false; N]; N]);
    let mut set = |r: i32, c: i32, v: bool| {
        if (0..N as i32).contains(&r) && (0..N as i32).contains(&c) {
            m[r as usize][c as usize] = v;
            used[r as usize][c as usize] = true;
        }
    };
    let n = N as i32;
    for (r, c) in [(3, 3), (3, n - 4), (n - 4, 3)] {
        for (y, x) in (-4..=4).flat_map(|y| (-4..=4).map(move |x| (y, x))) {
            set(r + y, c + x, !matches!(i32::max(x.abs(), y.abs()), 2 | 4));
        }
    }
    for i in 8..n - 8 {
        set(6, i, i % 2 == 0);
        set(i, 6, i % 2 == 0);
    }
    for (y, x) in (-2..=2).flat_map(|y| (-2..=2).map(move |x| (y, x))) {
        set(26 + y, 26 + x, i32::max(x.abs(), y.abs()) != 1);
    }
    // What kind of code this is, with its own check bits.
    let kind = 1u32 << 3;
    let check = (0..10).fold(kind, |c, _| (c << 1) ^ ((c >> 9) * 0x537));
    let info = (kind << 10 | check) ^ 0x5412;
    let bit = |i: i32| info >> i & 1 == 1;
    (0..6).for_each(|i| set(i, 8, bit(i)));
    set(7, 8, bit(6));
    set(8, 8, bit(7));
    set(8, 7, bit(8));
    (9..15).for_each(|i| set(8, 14 - i, bit(i)));
    (0..8).for_each(|i| set(8, n - 1 - i, bit(i)));
    (8..15).for_each(|i| set(n - 15 + i, 8, bit(i)));
    set(n - 8, 8, true);
    // The bits go up and down in pairs of columns from the right, with a checkerboard flipped over them.
    let (mut i, mut right) = (0, N - 1);
    loop {
        for v in 0..N {
            for c in [right, right - 1] {
                let r = if (right + 1) & 2 == 0 { N - 1 - v } else { v };
                if used[r][c] {
                    continue;
                }
                let on = i < code.len() * 8 && code[i >> 3] >> (7 - (i & 7)) & 1 == 1;
                m[r][c] = on ^ ((r + c) % 2 == 0);
                i += 1;
            }
        }
        right = match right {
            8 => 5,
            1 | 2 => return Ok(m),
            r => r - 2,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_code_is_the_one_scanners_read() {
        let code = make("http://192.168.100.200:47821/0123456789abcdef0123456789abcdef/").unwrap();
        if let Ok(path) = std::env::var("QR_OUT") {
            let mut text = String::from("P1\n328 328\n");
            for (y, x) in (0..328).flat_map(|y| (0..328).map(move |x| (y / 8, x / 8))) {
                let on = (4..37).contains(&y) && (4..37).contains(&x) && code[y - 4][x - 4];
                text += if on { "1\n" } else { "0\n" };
            }
            std::fs::write(path, text).unwrap();
        }
        let sum = code.iter().flatten().fold(0xcbf29ce484222325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100000001b3));
        assert_eq!(sum, 12260659625064047921);
        assert!(make(&"x".repeat(79)).is_err() && make(&"x".repeat(78)).is_ok() && make("").is_ok());
    }
}
