//! The System/38 toy image kind (`[machine] image = "s38-toy"`): a flat image -- an IMP program
//! whose first bytes are its Control Address Table (SC21-9037-03 Fig. 2-2) -- placed at real 0
//! of the declared main store and started on the IMPI processor as `Arch::S38`.
//!
//! **What stands for the IMPL.**  On the real machine an IMPL (or the SCA's alternate IMPL, which
//! loads the service monitor SM1) leaves the VMC load in main store, and the HMC dispatcher
//! switches to the task the CAT's prime TDQ (+0x50) names (SC21 p.9-2).  Here the image is the
//! whole load and nothing else is written: no AS/400 hand-over value (no MCA fields, VPD, SP
//! storage or HLIC tables), no defective frame table (a zeroed store has no bad frame).  The
//! image is expected to name its objects V=R (SIDs 0000 0100..), as SM1's does; a V=V address
//! translates only through the hash table and primary directory its CAT names, if any.

use std::path::Path;

use crate::image::EnvironmentError;

/// The S/38 toy's main store when the chassis does not say: 2 MB (a 5381 model 3-5's V=R
/// window, SC21 p.2-13).
pub const MAIN_STORE_DEFAULT: u64 = 2 << 20;
/// The largest main store the S/38 V=R window reaches (SIDs 0100..02FF, 32 MB).
pub const MAIN_STORE_MAX: u64 = 32 << 20;

/// An S/38 image placed: its bytes, the main store, what the banner says of it.
#[derive(Clone, Debug)]
pub struct S38Placement {
    pub image: Vec<u8>,
    pub main_store: u64,
    pub lines: Vec<String>,
}

impl S38Placement {
    /// The image in the file `path` for a main store of `main_store` bytes.
    pub fn from_file(path: &Path, main_store: u64) -> Result<S38Placement, EnvironmentError> {
        let image = std::fs::read(path).map_err(|e| EnvironmentError(format!("the S/38 image {}: {e}", path.display())))?;
        Self::from_image(image, main_store, &path.display().to_string())
    }

    /// `image` (named `what` in the banner) for a main store of `main_store` bytes.
    pub fn from_image(image: Vec<u8>, main_store: u64, what: &str) -> Result<S38Placement, EnvironmentError> {
        if main_store == 0 || main_store > MAIN_STORE_MAX || main_store % (64 << 10) != 0 {
            return Err(EnvironmentError(format!("main store {main_store} bytes: the S/38 wants 64 KB blocks up to {} MB (its V=R window)", MAIN_STORE_MAX >> 20)));
        }
        if image.len() < 0x58 {
            return Err(EnvironmentError(format!("the S/38 image {what}: {} bytes, shorter than the CAT's prime TDQ entry (+0x50..0x57)", image.len())));
        }
        if image.len() as u64 > main_store {
            return Err(EnvironmentError(format!("the S/38 image {what}: {} bytes, over the main store's {main_store}", image.len())));
        }
        let six = |at: usize| image[at..at + 6].iter().fold(0u64, |v, b| v << 8 | *b as u64);
        let prime = six(0x52);
        let vr = solstice_cpu_impi::address::Arch::S38.as_vr(solstice_cpu_impi::address::VirtualAddress::new(prime));
        let Some(real) = vr else {
            return Err(EnvironmentError(format!("the S/38 image {what}: CAT+52, the prime TDQ, is {prime:012X}, not an S/38 V=R address (0000 0100 xxxx ..)")));
        };
        let lines = vec![
            format!("IML| the S/38 image {what}: {} bytes at real 0 of a {} KB main store, the rest zero", image.len(), main_store >> 10),
            format!("IML| its CAT: prime TDQ (+52) {prime:012X} = real {:06X}, SVL table (+62) {:012X}, ACQ (+6A) {:012X}", real.bits(), six(0x62), six(0x6A)),
            "IML| nothing else is written: no AS/400 hand-over (MCA, VPD, SP storage, HLIC tables); the HMC dispatches the prime TDQ's first TDE".to_string(),
        ];
        Ok(S38Placement { image, main_store, lines })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_must_name_its_prime_tdq_v_eq_r() {
        let mut img = vec![0u8; 0x100];
        assert!(S38Placement::from_image(img.clone(), MAIN_STORE_DEFAULT, "t").unwrap_err().0.contains("not an S/38 V=R"));
        img[0x52..0x58].copy_from_slice(&[0, 0, 1, 0, 3, 0x58]);
        let p = S38Placement::from_image(img.clone(), MAIN_STORE_DEFAULT, "t").unwrap();
        assert!(p.lines[1].contains("real 000358"), "{:?}", p.lines);
        assert!(S38Placement::from_image(img.clone(), 100_000, "t").is_err(), "64 KB blocks");
        assert!(S38Placement::from_image(img, 64 << 20, "t").is_err(), "beyond the V=R window");
    }
}
