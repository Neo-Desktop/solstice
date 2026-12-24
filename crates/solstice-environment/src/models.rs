//! The models a machine presents, by the model its system unit's VPD names (`[machine] model`):
//! what each model's machine is.  These are facts of the machine, not of the image, so they are
//! here and not in the role table.

/// One model's machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Model {
    /// The model, as the VPD names it.
    pub model: &'static str,
    /// The machine type, which `init` writes into a new machine's service processor store.
    pub machine_type: &'static str,
    /// Its processor's instruction-cache block, in bytes.
    pub instruction_block: u32,
    /// Its processor's data-cache line, in bytes: the line `dcbz` zeroes.
    pub data_line: u32,
}

/// The reference 9401-150, whose system unit every machine has underneath.
pub const REFERENCE: Model = Model { model: "150", machine_type: "9401", instruction_block: 64, data_line: 32 };

/// The models the machine knows.
pub const MODELS: &[Model] = &[
    REFERENCE,
    Model { model: "810", machine_type: "9406", instruction_block: 128, data_line: 128 },
    Model { model: "820", machine_type: "9406", instruction_block: 128, data_line: 128 },
];

/// The model `name` names ([`MODELS`]), surrounding blanks ignored.
pub fn model(name: &str) -> Option<&'static Model> {
    let name = name.trim();
    MODELS.iter().find(|m| m.model == name)
}

/// The models [`MODELS`] names, for a refusal.
pub fn known() -> String {
    MODELS.iter().map(|m| format!("{:?}", m.model)).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::placement::ProcessorCacheVpd;
    use solstice_machine_ppcas::{Machine, PowerPcMachine};

    #[test]
    fn every_models_lines_are_lines_the_processor_takes() {
        let mut m = Machine::new(0);
        for row in MODELS {
            assert!(row.instruction_block.is_power_of_two(), "{row:?}");
            assert!(row.model.len() <= 4 && row.machine_type.len() == 4 && row.machine_type.bytes().all(|b| b.is_ascii_digit()), "{row:?}");
            m.declare_data_cache_line(row.data_line).unwrap_or_else(|e| panic!("{row:?}: {e}"));
        }
        let mut names: Vec<&str> = MODELS.iter().map(|m| m.model).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), MODELS.len(), "one row a model");
    }

    #[test]
    fn the_150_is_the_modelled_processor() {
        let m = model(" 150 ").unwrap();
        assert_eq!((m.instruction_block, m.data_line), (ProcessorCacheVpd::MODELLED.instruction_block, ProcessorCacheVpd::MODELLED.data_line));
        assert_eq!(m, &REFERENCE);
        assert_eq!(model("820").map(|m| (m.machine_type, m.instruction_block, m.data_line)), Some(("9406", 128, 128)));
        assert_eq!(model("810").map(|m| (m.machine_type, m.instruction_block, m.data_line)), Some(("9406", 128, 128)));
        assert_eq!(model("170"), None);
        assert_eq!(known(), "\"150\", \"810\", \"820\"");
    }
}
