//! Disassembly text.
//!
//! [`Style::Architected`] is the compact architected listing: this crate's mnemonic (or
//! `?XX`), the extender and the operands as the formats give them, one text per form; the
//! tests below pin it character for character.  [`Style::Named`] resolves extended opcodes and
//! the AS/400 additions to names (`STTOD`, `MVWI`, `LSGB`...) and shows an unassigned
//! extender as `UNKNOWN(bytes)`.

use crate::decode::{Format, Insn, Instruction, Op};

/// Which text to produce.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// The architected listing's text.
    Architected,
    /// Extenders resolved; AS/400 additions by this crate's names; `UNKNOWN(..)` for the rest.
    Named,
}

/// The text of one instruction.
pub fn text(insn: &Insn, style: Style) -> String {
    match style {
        Style::Architected => architected(insn),
        Style::Named => named(insn),
    }
}

fn pad(mn: &str) -> String {
    format!("{:<7}", mn)
}

/// The architected listing's text of `i`, by its format.
fn architected(i: &Insn) -> String {
    let d = i.def();
    let r = &i.raw;
    let mn = match d.listed {
        Some(m) => m.to_string(),
        None => format!("?{:02X}", r[0]),
    };
    let f = d.fmt;
    match i.len {
        2 => {
            if f == Format::Rrn {
                format!("{} {:02X}", pad(&mn), r[1])
            } else {
                format!("{} {:X},{:X}", pad(&mn), r[1] >> 4, r[1] & 15)
            }
        }
        4 => {
            let (a, b) = (r[1] >> 4, r[1] & 15);
            let (b2, d2) = i.bd_23();
            let i16 = i.i16_23();
            match f {
                Format::Rib => match mn.as_str() {
                    "BC" => format!("{} m{:X},@{:04X}", pad(&mn), b, i16),
                    "BU" => format!("{} @{:04X}", pad(&mn), i16),
                    _ => format!("{} R{:X},@{:04X}", pad(&mn), a, i16),
                },
                Format::Rij => format!(
                    "{} m{:X},@{:04X}   (+{:02X})",
                    pad(&mn),
                    b,
                    i.target().unwrap_or(0),
                    r[3]
                ),
                Format::Rijb => format!(
                    "{} r{:X},mask {:02X},@{:04X}",
                    pad(&mn),
                    a,
                    r[2],
                    i.target().unwrap_or(0)
                ),
                _ if r[0] == 0x5A && b == 1 => format!(
                    "{} {:03X}(B{:X}),m{:X}   ('1' if CC in mask else '0')",
                    pad("SETIND"),
                    d2,
                    b2,
                    a
                ),
                Format::Ri => format!("{} R{:X},{:X},{:04X}", pad(&mn), a, b, i16),
                Format::Si => format!("{} {:03X}(B{:X}),{:02X}", pad(&mn), d2, b2, r[1]),
                _ => format!("{} {:X},{:X},{:03X}(B{:X})", pad(&mn), a, b, d2, b2),
            }
        }
        _ => {
            let (b1, d1) = i.bd_23();
            let (b2, d2) = i.bd_45();
            let i16 = i.i16_45();
            match f {
                Format::Sib => format!(
                    "{} {:03X}(B{:X}),{:02X},@{:04X}",
                    pad(&mn),
                    d1,
                    b1,
                    r[1],
                    i16
                ),
                Format::Calli => format!(
                    "{} {:03X}(B{:X}),@{:04X},i{:X}",
                    pad(&mn),
                    d1,
                    b1,
                    i16,
                    r[1] >> 4
                ),
                Format::Si6 => format!(
                    "{} {:03X}(B{:X}),{:04X}   [{:02X}]",
                    pad(&mn),
                    d1,
                    b1,
                    i16,
                    r[1]
                ),
                Format::Sif => format!(
                    "{} {:03X}(B{:X}),{:02X},L{:02X}",
                    pad(&mn),
                    d1,
                    b1,
                    r[4],
                    r[1]
                ),
                Format::Six => format!(
                    "{} B{:X},{:03X}(B{:X}),{:04X}",
                    pad(&mn),
                    r[1] >> 4,
                    d1,
                    b1,
                    i16
                ),
                _ => format!(
                    "{} {:03X}(B{:X}),{:03X}(B{:X}),L{:02X}",
                    pad(&mn),
                    d1,
                    b1,
                    d2,
                    b2,
                    r[1]
                ),
            }
        }
    }
}

use crate::system::hex;

/// The family's mnemonic and operands; a named form no family decodes with its operands in the
/// shape the extended group gives them; `UNKNOWN(bytes)` for bytes nothing names.
fn named(i: &Insn) -> String {
    let insn = Instruction::of(*i);
    let Some(name) = insn.name() else {
        return format!("UNKNOWN({})", hex(i.bytes()));
    };
    let operands = match insn.op {
        Op::Unassigned => unexecuted_operands(i),
        op => op.operands(),
    };
    format!("{} {}", pad(name.mnemonic), operands).trim_end().to_string()
}

/// The operands of a named form no family decodes (the processor-assist forms, RACM, DIAG, the
/// BE forms, SPSFR, SETTM, RECVKM): none for EIAS and DIAS, the register of 0D, the float
/// register of 0E (byte 1's high nibble for SETTM, as the V3R2 disassembler's operand formatter
/// prints it), DIAG's storage operand, INJMCK's storage operand then byte 1's high nibble,
/// SETEH's two storage operands, the BE group's two storage operands and byte 1's high nibble,
/// B7's register, search type and two storage operands, else the architected operand text.
fn unexecuted_operands(i: &Insn) -> String {
    let r = &i.raw;
    let (b1, d1) = i.bd_23();
    match r[0] {
        0x0D if matches!(r[1] & 15, 0xE | 0xF) => String::new(),
        0xBE if r[1] & 15 == 0xD => {
            let (b2, d2) = i.bd_45();
            format!("{:03X}(B{:X}),{:03X}(B{:X})", d1, b1, d2, b2)
        }
        0x0D => format!("{:X}", r[1] >> 4),
        // the float register of SPSFR; SETTM's operand is byte 1's high nibble
        0x0E if r[1] & 15 == 0xB => format!("{:X}", r[1] >> 4),
        0x0E => format!("F{:X}", r[1] >> 4),
        0x6D if r[1] & 15 == 0x7 => format!("{:03X}(B{:X})", d1, b1),
        0x6D => format!("{:03X}(B{:X}),{:X}", d1, b1, r[1] >> 4),
        0xB7 => {
            let (b2, d2) = i.bd_45();
            format!("B{:X},{:X},{:03X}(B{:X}),{:03X}(B{:X})", r[1] >> 4, r[1] & 15, d1, b1, d2, b2)
        }
        0xBE => {
            let (b2, d2) = i.bd_45();
            format!("{:03X}(B{:X}),{:03X}(B{:X}),x{:X}", d1, b1, d2, b2, r[1] >> 4)
        }
        _ => {
            let t = architected(i);
            let rest = t.get(8..).unwrap_or("");
            let rest = rest.split("   (").next().unwrap_or(rest);
            rest.split("   [").next().unwrap_or(rest).to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{decode, ilen};

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len() / 2).map(|k| u8::from_str_radix(&hex[2 * k..2 * k + 2], 16).unwrap()).collect()
    }

    /// The architected text of a form of every format and every extended opcode: this crate's
    /// own format, pinned here character for character.
    #[test]
    fn the_architected_text_keeps_its_pinned_forms() {
        let cases = [
            ("0000", "?00     0,0"),
            ("0153", "SLL     5,3"),
            ("0D2D", "ext0D   2,D"),
            ("0D18", "ext0D   1,8"),
            ("0D29", "ext0D   2,9"),
            ("0E1D", "?0E     1,D"),
            ("0E14", "?0E     1,4"),
            ("0E1C", "?0E     1,C"),
            ("05F3", "?05     F,3"),
            ("1532", "LR      3,2"),
            ("1612", "?16     1,2"),
            ("1D7F", "MVMC    7,F"),
            ("1F05", "SVLM    05"),
            ("2649", "?26     4,9"),
            ("3412", "?34     1,2"),
            ("3F21", "SVL0    21"),
            ("0812", "?08     1,2"),
            ("6B210010", "?6B     2,1,010(B0)"),
            ("4000AAAA", "?40     0,0,AAA(BA)"),
            ("4210FF00", "CLBRI   R1,0,FF00"),
            ("5088FFFE", "AHRI    R8,8,FFFE"),
            ("51F8ED97", "?51     F,8,D97(BE)"),
            ("515D0003", "?51     5,D,003(B0)"),
            ("5A312040", "SETIND  040(B2),m3   ('1' if CC in mask else '0')"),
            ("5A052040", "XHRI    R0,5,2040"),
            ("5A245000", "XHRI    R2,4,5000"),
            ("5AB00100", "XHRI    RB,0,0100"),
            ("4E0A0010", "JC      mA,@1014   (+10)"),
            ("5E2A8010", "JBN     r2,mask 80,@1014"),
            ("6E8A1234", "BC      mA,@1234"),
            ("6F001234", "BU      @1234"),
            ("4F501234", "BAL     R5,@1234"),
            ("8E301234", "BCT     R3,@1234"),
            ("6D202010", "ext6D   2,0,010(B2)"),
            ("6D5A2010", "ext6D   5,A,010(B2)"),
            ("6D172010", "ext6D   1,7,010(B2)"),
            ("71512030", "ext71   5,1,030(B2)"),
            ("78150F00", "?78     1,5,F00(B0)"),
            ("79502010", "ext79   5,0,010(B2)"),
            ("795E0000", "ext79   5,E,000(B0)"),
            ("80322040", "ext80   3,2,040(B2)"),
            ("80D84000", "ext80   D,8,000(B4)"),
            ("83092040", "ext83   0,9,040(B2)"),
            ("83D60000", "ext83   D,6,000(B0)"),
            ("9158200C", "ext91   5,8,00C(B2)"),
            ("9150200C", "ext91   5,0,00C(B2)"),
            ("4B110010", "SACM    010(B0),11"),
            ("66013040", "SENDC   040(B3),01"),
            ("94302010", "L       3,0,010(B2)"),
            ("7ADF01B4", "?7A     D,F,1B4(B0)"),
            ("557C5040", "?55     7,C,040(B5)"),
            ("7E000010", "EX      0,0,010(B0)"),
            ("A0002010FFEA", "AHI     010(B2),FFEA   [00]"),
            ("A1002010FFFF", "?A1     010(B2),FFF(BF),L00"),
            ("A15F12345678", "?A1     234(B1),678(B5),L5F"),
            ("A13D20100008", "?A1     010(B2),008(B0),L3D"),
            ("B15400010000", "?B1     001(B0),000(B0),L54"),
            ("D04020100040", "CBIBE   010(B2),40,@0040"),
            ("AC0F50004000", "MVBIP   000(B5),40,L0F"),
            ("AD3020100008", "CSA     B3,010(B2),0008"),
            ("EF1020100100", "CALLI   010(B2),@0100,i1"),
            ("CB0F20103000", "MVC     010(B2),000(B3),L0F"),
            ("AE0120103020", "extAE   010(B2),020(B3),L01"),
            ("BEF820198734", "extBE   019(B2),734(B8),LF8"),
            ("BE0E20003000", "extBE   000(B2),000(B3),L0E"),
            ("CE0320103020", "extCE   010(B2),020(B3),L03"),
            ("EC0130883090", "extEC   088(B3),090(B3),L01"),
            ("ED0030983098", "extED   098(B3),098(B3),L00"),
            ("A70F20103000", "?A7     010(B2),000(B3),L0F"),
            ("B6A802202000", "?B6     220(B0),000(B2),LA8"),
            ("FF0000000000", "?FF     000(B0),000(B0),L00"),
            ("E9F120103000", "CLCR    010(B2),000(B3),LF1"),
            ("F02120103000", "AP      010(B2),000(B3),L21"),
            ("EE0120104000", "?EE     010(B2),000(B4),L01"),
        ];
        for (hex, want) in cases {
            let i = decode(&bytes(hex), 0x1000).unwrap();
            assert_eq!(i.bytes().len() * 2, hex.len(), "{hex}");
            assert_eq!(text(&i, Style::Architected), want, "{hex}");
        }
    }

    /// Every first byte x every second byte x three operand tails (the families' and the census's
    /// patterns): the architected text, this crate's own format, hashes (FNV-1a 64) to the value
    /// this test pins, so the text cannot change unnoticed.
    #[test]
    fn the_architected_text_of_every_pattern_is_unchanged() {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut n = 0;
        for op in 0..=255u8 {
            for second in 0..=255u8 {
                for t in [[0x20u8, 0x34, 0x10, 0x56], [0x00, 0x10, 0x00, 0x20], [0x00, 0x10, 0x00, 0x02]] {
                    let mut b = vec![op, second, t[0], t[1], t[2], t[3]];
                    b.truncate(ilen(op));
                    let s = text(&decode(&b, 0x1000).unwrap(), Style::Architected);
                    for x in s.bytes().chain(std::iter::once(b'\n')) {
                        h ^= x as u64;
                        h = h.wrapping_mul(0x0000_0100_0000_01B3);
                    }
                    n += 1;
                }
            }
        }
        assert_eq!((h, n), (0x7d52_e796_6f56_9951, 196_608));
    }

    /// The queue forms that select by a key and mask, or by a described key and wait, print
    /// the register, (the search type,) and both storage operands.
    #[test]
    fn the_key_search_queue_forms_print_their_operands() {
        let named = |h: &str| text(&decode(&bytes(h), 0x1000).unwrap(), Style::Named);
        assert_eq!(named("BEDFC00033B0"), "DQMKM   BD,000(BC),3B0(B3)");
        assert_eq!(named("BE5F20103040"), "DQMKM   B5,010(B2),040(B3)");
        assert_eq!(named("B7D850802000"), "RECVKM  BD,8,080(B5),000(B2)");
    }

    /// The names the families give carry the statuses this crate's opcode table and extender
    /// lists give, `Undocumented` for the forms nothing named; the forms no family
    /// decodes keep the manual's names; unnamed extenders and unassigned bytes have none.
    #[test]
    fn the_family_names_carry_the_statuses() {
        use crate::decode::Status::*;
        let want = [
            ("0D10", Some(("ETD", Documented))),
            ("0D2D", Some(("LSGB", Undocumented))),
            ("0D29", Some(("0D.9", Undocumented))),
            ("0D13", Some(("RACM", Documented))),
            ("0D0E", Some(("EIAS", Undocumented))),
            ("0D0F", Some(("DIAS", Undocumented))),
            ("0D3B", Some(("0D.B", Undocumented))),
            ("0E1D", Some(("SXW", Undocumented))),
            ("0E1C", Some(("CSBBH", Undocumented))),
            ("1D7F", Some(("OWR", Undocumented))),
            ("1612", Some(("MWR", Undocumented))),
            ("05F3", Some(("05", Undocumented))),
            ("51F21000", Some(("SLLW", Undocumented))),
            ("515D0003", Some(("51.D", Undocumented))),
            ("6D172010", Some(("DIAG", Documented))),
            ("6D4C2010", Some(("INJMCK", Undocumented))),
            ("BE1D20103000", Some(("SETEH", Undocumented))),
            ("781F0010", Some(("STRF", Undocumented))),
            ("0E12", Some(("TLFR", Undocumented))),
            ("0E13", Some(("TSFR", Undocumented))),
            ("0E17", Some(("SPSFR", Undocumented))),
            ("0E18", Some(("LXSFR", Undocumented))),
            ("0E19", None),
            ("0E1B", Some(("SETTM", Undocumented))),
            ("6D5A2010", Some(("STWST", Undocumented))),
            ("83092040", Some(("STSOP", Documented))),
            ("4B110010", Some(("SACM", Documented))),
            ("7D110010", Some(("CSH", Documented))),
            ("A1002010FFFF", Some(("MVWI", Undocumented))),
            ("A10D20100008", Some(("IXW", Undocumented))),
            ("B10400010000", Some(("CALWI", Undocumented))),
            ("8D120010", Some(("CALHIL", Undocumented))),
            ("D20120103000", Some(("CVZPX", Undocumented))),
            ("CE1620103000", Some(("CVLFBT", Undocumented))),
            ("CE1C20103000", Some(("CVLFDF", Documented))),
            ("AE1620103000", Some(("CVSFBT", Undocumented))),
            ("AE1520103000", None),
            ("CE1520103000", None),
            ("EC0032D432DC", Some(("MWS", Documented))),
            ("EC0130883090", Some(("MLWS", Undocumented))),
            ("EC0230883090", None),
            ("ED0032A83138", Some(("DWS", Documented))),
            ("ED01309830A0", Some(("DLWS", Undocumented))),
            ("ED0F309830A0", None),
            ("BE1320103000", Some(("TRR", Documented))),
            ("BEDFC00033B0", Some(("DQMKM", Undocumented))),
            ("B7D850802000", Some(("RECVKM", Undocumented))),
            ("BE0CCB002008", Some(("BE.C", Undocumented))),
            ("A70F20103000", Some(("A7", Undocumented))),
            ("0000", None),
        ];
        for (hex, w) in want {
            let i = decode(&bytes(hex), 0x1000).unwrap();
            let got = i.name().map(|n| (n.mnemonic, n.status));
            assert_eq!(got, w, "{hex}");
        }
    }

    /// The 0E forms print byte 1's high nibble: a float register for TSFR, SPSFR and LXSFR, a
    /// plain nibble for SETTM (operand code 19 of the V3R2 disassembler's operand formatter).
    #[test]
    fn the_float_one_register_group_prints_its_nibble() {
        for (hex, want) in [("0E13", "TSFR    F1"), ("0E78", "LXSFR   F7"), ("0E17", "SPSFR   F1"), ("0E1B", "SETTM   1"), ("0E0B", "SETTM   0")] {
            let i = decode(&bytes(hex), 0x1000).unwrap();
            assert_eq!(named(&i), want, "{hex}");
        }
    }

    /// The processor-assist forms print with the disassembler's operand layout: none for EIAS
    /// and DIAS (byte 1's high nibble is not printed), INJMCK its storage operand then byte 1's
    /// high nibble, SETEH its two storage operands; DIAG its storage operand (`6D 0 7 B1,D1`,
    /// SC21-9037-03 p.10-167), byte 1's high nibble not printed.  The
    /// neighbouring forms keep theirs: RACM none, 0D.B its base register, the BE conversions the
    /// nibble.
    #[test]
    fn the_processor_assist_forms_print_as_the_disassembler_lists_them() {
        for (hex, want) in [
            ("0D0E", "EIAS"),
            ("0D5E", "EIAS"),
            ("0D0F", "DIAS"),
            ("0D7F", "DIAS"),
            ("6D172010", "DIAG    010(B2)"),
            ("6D772010", "DIAG    010(B2)"),
            ("6D4C3020", "INJMCK  020(B3),4"),
            ("6D0C2010", "INJMCK  010(B2),0"),
            ("BE1D20103024", "SETEH   010(B2),024(B3)"),
            ("0D13", "RACM"),
            ("BE1420103000", "CVTCM   010(B2),000(B3),x1"),
            ("0D3B", "0D.B    B3"),
        ] {
            let i = decode(&bytes(hex), 0x1000).unwrap();
            assert_eq!(text(&i, Style::Named), want, "{hex}");
        }
    }
}
