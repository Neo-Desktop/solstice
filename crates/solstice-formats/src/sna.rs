//! SNA compression, as the System/38's load/dump writes a block of a save: a stream of control
//! bytes, each the kind in its two high bits and a count in the six low ones -- `00` the count
//! of literal bytes that follow, `10` that many blanks (X'40'), `11` that many copies of the
//! one byte that follows.

/// `b` expanded; `None` when it does not decode as a compressed block (a control byte of kind
/// `01`, or a count that runs past the end).
pub fn expand(b: &[u8]) -> Option<Vec<u8>> {
    let (mut out, mut i) = (Vec::with_capacity(b.len() * 4), 0);
    while i < b.len() {
        let (c, n) = (b[i], usize::from(b[i] & 0x3F));
        match c >> 6 {
            0 => {
                out.extend_from_slice(b.get(i + 1..i + 1 + n)?);
                i += 1 + n;
            }
            2 => {
                out.resize(out.len() + n, 0x40);
                i += 1;
            }
            3 => {
                let v = *b.get(i + 1)?;
                out.resize(out.len() + n, v);
                i += 2;
            }
            _ => return None,
        }
    }
    Some(out)
}

/// `b` compressed as the System/38's tape attachment compresses a block (GA21-9800-01 p.99:
/// string counts of 2-63 for the prime character X'40' and 3-63 for any other, literal runs of
/// up to 63 bytes between them), each 512-byte page on its own: no run or literal crosses a page
/// boundary.  So compressed, every compressed block of CPF's R8M0 distribution tape comes out
/// byte for byte as it is on the tape.  [`expand`] gives `b` back.
pub fn compress(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len() / 2 + 2);
    for page in b.chunks(512) {
        compress_into(page, &mut out);
    }
    out
}

fn compress_into(b: &[u8], out: &mut Vec<u8>) {
    let mut lit: Vec<u8> = Vec::new();
    let flush = |out: &mut Vec<u8>, lit: &mut Vec<u8>| {
        for chunk in lit.chunks(63) {
            out.push(chunk.len() as u8);
            out.extend_from_slice(chunk);
        }
        lit.clear();
    };
    let mut i = 0;
    while i < b.len() {
        let v = b[i];
        let run = b[i..].iter().take(63).take_while(|&&x| x == v).count();
        if (v == 0x40 && run >= 2) || run >= 3 {
            flush(out, &mut lit);
            if v == 0x40 {
                out.push(0x80 | run as u8);
            } else {
                out.extend_from_slice(&[0xC0 | run as u8, v]);
            }
            i += run;
        } else {
            lit.push(v);
            i += 1;
        }
    }
    flush(out, &mut lit);
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_block_compresses_with_blank_and_repeat_runs_and_expands_back() {
        let block: Vec<u8> = [&[0xC1, 0x40, 0xC2][..], &[0x40; 70], &[0, 0, 0, 0], &[0xC3, 0xC3], &[0xC4; 64][..]].concat();
        let c = super::compress(&block);
        assert_eq!(c[..5], [0x03, 0xC1, 0x40, 0xC2, 0xBF], "a lone blank is literal; 63 blanks, then the rest");
        assert_eq!(super::expand(&c), Some(block));
        assert_eq!(super::compress(&[]), Vec::<u8>::new());
        let long: Vec<u8> = (0..200u8).collect();
        assert_eq!(super::expand(&super::compress(&long)), Some(long), "literal runs of at most 63");
        // a run across a page boundary is cut there: 33 zeros at 480..513 are 32 + a literal 1
        let mut page = vec![0xC1; 600];
        page[480..513].fill(0);
        let c = super::compress(&page);
        assert_eq!(super::expand(&c), Some(page));
        assert!(c.windows(2).any(|w| w == [0xE0, 0x00]), "the 32 zeros before the boundary");
    }

    #[test]
    fn a_compressed_block_expands_and_a_bad_one_does_not() {
        assert_eq!(super::expand(&[0x02, 0xC1, 0xC2, 0x83, 0xC4, 0x00]), Some(vec![0xC1, 0xC2, 0x40, 0x40, 0x40, 0, 0, 0, 0]));
        assert_eq!(super::expand(&[0x41]), None, "kind 01");
        assert_eq!(super::expand(&[0x03, 0xC1]), None, "a count past the end");
        assert_eq!(super::expand(&[0xC2]), None, "a repeat with no byte");
        assert_eq!(super::expand(&[]), Some(Vec::new()));
    }
}
