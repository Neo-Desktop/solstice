use super::*;

#[test]
fn the_shipped_table_loads_and_names_the_load_source_file() {
    let p = default();
    assert!(!p.roles().is_empty());
    let load_source = p.medium("lic_directory_file").unwrap();
    assert!(!load_source.is_empty());
    assert!(DEFAULT_TABLE.contains(&format!("lic_directory_file = \"{load_source}\"")), "the role table's own value");
    assert_eq!(p.image().text("vector_object").unwrap(), "80900702");
    assert_eq!(p.layout("layout").unwrap().int("load_table_pointer").unwrap(), 0x4020);
    assert_eq!(p.layout("requests").unwrap().int("power_off_call").unwrap(), 0x8000_0000_0000_0001);
    assert!(p.layout("bus").is_err());
    assert!(p.medium("nothing").unwrap_err().0.contains("no media constant"));
}

#[test]
fn no_release_declares_where_its_copies_are_kept() {
    // the installed load source's own LID directory says where each copy is kept, and the
    // copy's own description where it executes
    let p = default();
    let load_source = p.layout("load_source").unwrap();
    assert!(load_source.sub("segments").is_err());
    assert!(p.layout("execution").is_err());
}

#[test]
fn every_site_role_names_a_rule_and_no_instruction_words() {
    // the shipped table loads, so every site row names a rule with its parameters and carries
    // no instruction words, register, field or object (`rows_are_checked_as_they_load`)
    let p = default();
    assert_eq!(p.of_kind(Kind::Site).count(), 14);
    assert!(p.layout("layout").unwrap().table().get("ipl_parameters_toc_slot").is_none());
    assert!(toml::parse(DEFAULT_TABLE).unwrap().get("signature_sets").is_none());
}

#[test]
fn the_service_tools_console_choice_is_a_linked_site_found_by_its_rule() {
    let p = default();
    let linked: Vec<&Role> = p.of_kind(Kind::LinkedSite).collect();
    assert_eq!(linked.len(), 1);
    let role = linked[0];
    assert_eq!((role.name.as_str(), role.rule.as_deref()), ("ide.console_choice", Some("simulator_choice")));
    for key in site_rules::parameters("simulator_choice") {
        assert!(role.params.contains_key(*key), "{key}");
    }
    let range = p.layout("load_source").unwrap().ints("linked_code_segments").unwrap();
    assert!(range.len() == 2 && range[0] <= range[1], "{range:x?}");
}

#[test]
fn a_linked_site_role_without_its_rules_parameters_is_refused() {
    let e = table("kind = \"linked_site\"\nsymbol = \"f\"\nrule = \"simulator_choice\"").unwrap_err();
    assert!(e.0.contains("rule simulator_choice needs the parameter(s) mode_byte"), "{e}");
}

fn table(row: &str) -> Result<Profile, ProfileError> {
    Profile::from_text(&format!("[roles.\"x.y\"]\n{row}\n"), "t.toml")
}

#[test]
fn rows_are_checked_as_they_load() {
    for (row, part) in [
        ("kind = \"vector\"", "kind \"vector\" is not one of site, linked_site, function, opcode"),
        ("symbol = \"f\"", "kind (none) is not one of"),
        ("kind = \"site\"\nrule = \"trap_return\"", "a site needs a symbol"),
        ("kind = \"linked_site\"\nrule = \"trap_return\"", "a linked_site needs a symbol"),
        ("kind = \"function\"", "a function needs a symbol"),
        ("kind = \"site\"\nsymbol = \"f\"", "rule (none) is not one of"),
        ("kind = \"site\"\nsymbol = \"f\"\nrule = \"exact_words\"", "rule \"exact_words\" is not one of"),
        ("kind = \"site\"\nsymbol = \"f\"\nrule = \"mode_gate\"\nparams = { mode_byte = 0x78 }", "rule mode_gate needs the parameter(s) type_byte, chain_window"),
        ("kind = \"linked_site\"\nsymbol = \"f\"\nrule = \"simulator_choice\"", "needs the parameter(s) mode_byte"),
        ("kind = \"site\"\nsymbol = \"f\"\nrule = \"trap_return\"\nobject = \"80900701\"", "names no object: its function is found by its name in whichever placed object"),
        ("kind = \"site\"\nsymbol = \"f\"\nrule = \"trap_return\"\nwords = [1]\nindex = 0", "unknown key(s) index, words"),
        ("kind = \"function\"\nsymbol = \"f\"\nrule = \"trap_return\"", "a function has no rule"),
        ("kind = \"opcode\"\nrule = \"trap_return\"\nopcode = 60", "a opcode has no rule"),
        ("kind = \"opcode\"", "an opcode role needs `opcode`"),
        ("kind = \"opcode\"\nopcode = -1", "`opcode` is not a primary opcode"),
        ("kind = \"site\"\nsymbol = 7\nrule = \"trap_return\"", "`symbol` is a integer, not a string"),
        ("kind = \"site\"\nsymbol = \"f\"\nrule = \"null_tested_global\"\nparams = { load_window = \"6\", test_window = 3 }", "parameter load_window is a string, not an integer"),
        ("kind = \"site\"\nsymbol = \"f\"\nrule = \"trap_return\"\nparams = 3", "`params` is a integer, not a table"),
    ] {
        let e = table(row).unwrap_err();
        assert!(e.0.starts_with("role x.y: ") && e.0.contains(part), "{row}: {e}");
    }
    assert!(Profile::from_text("[media]\nx = \"y\"\n", "t.toml").unwrap_err().0.contains("has no roles"));
    assert!(Profile::from_text("[roles", "t.toml").unwrap_err().0.contains("does not load"));
    assert!(Profile::from_text("[roles]\nr = 1\n", "t.toml").unwrap_err().0.contains("role r: a integer is not a row"));
    assert!(Profile::load(Path::new("/nonexistent/roles.toml")).unwrap_err().0.contains("does not load"));
}

#[test]
fn a_role_keeps_its_rule_and_parameters() {
    let p = table("kind = \"site\"\nsymbol = \"f\"\nrule = \"mode_gate\"\nparams = { mode_byte = 0x78, type_byte = 0x16, chain_window = 12 }").unwrap();
    let r = p.role("x.y").unwrap();
    assert_eq!((r.kind, r.rule.as_deref(), r.param("type_byte").unwrap()), (Kind::Site, Some("mode_gate"), 0x16));
    assert!(r.param("nothing").unwrap_err().0.contains("no parameter nothing"));
    assert!(p.role("nothing").unwrap_err().0.contains("no role \"nothing\""));
    assert_eq!(p.symbols(), ["f"]);
    assert!(p.contains("x.y") && !p.contains("x.z"));
}

#[test]
fn the_static_directory_gate_and_the_heap_check_read_the_mode_byte_the_layout_names() {
    let p = default();
    let mode = p.layout("layout").unwrap().int("environment_mode_byte").unwrap() & 0xFF;
    for name in ["storage.static_directory_gate", "storage.heap_simulator_check"] {
        assert_eq!(p.role(name).unwrap().param("mode_byte").unwrap() as u64, mode, "{name}");
    }
}

/// A placed image of one function.
struct One(u64, Vec<u32>);

impl PlacedImage for One {
    fn ranges(&self, prefix: &str) -> Vec<(u64, u64, Option<String>)> {
        if "readLatch".starts_with(prefix) {
            vec![(self.0, self.0 + 4 * self.1.len() as u64, None)]
        } else {
            Vec::new()
        }
    }

    fn read(&self, real: u64, n: usize) -> Option<Vec<u8>> {
        let bytes: Vec<u8> = self.1.iter().flat_map(|w| w.to_be_bytes()).collect();
        let at = real.checked_sub(self.0)? as usize;
        bytes.get(at..at + n).map(<[u8]>::to_vec)
    }
}

#[test]
fn every_site_is_derived_and_a_role_without_one_stops_the_derivation() {
    let p = Profile::from_text(
        "[roles.\"latch\"]\nkind = \"site\"\nsymbol = \"readLatch\"\nrule = \"trap_return\"\n\
         [roles.\"timer\"]\nkind = \"function\"\nsymbol = \"timer\"\n\
         [roles.\"reserved\"]\nkind = \"opcode\"\nopcode = 60\n",
        "t.toml",
    )
    .unwrap();
    let img = One(0x2000, vec![0x6000_0000, 0x7FE0_0008, 0x4E80_0020]);
    let mut r = Resolver::new(&p, &img);
    let all = r.derive_all().unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!((all[0].0.as_str(), all[0].1.real, all[0].1.rule), ("latch", 0x2004, "trap_return"));
    assert_eq!(r.found("latch").unwrap().real, 0x2004);
    assert!(r.function("timer").unwrap().is_empty());
    assert!(r.sole_function("timer").unwrap_err().0.contains("0 function(s) named timer in the placed image, expected exactly 1 (no function)"));
    assert!(r.function("reserved").unwrap_err().0.contains("has no function (kind opcode)"));
    let none = One(0x2000, vec![0x6000_0000, 0x4E80_0020]);
    let e = Resolver::new(&p, &none).derive_all().unwrap_err().0;
    assert_eq!(e, "latch: rule trap_return found 0 site(s), expected exactly 1 in readLatch (0x2000..0x2008 in no object); candidates: none");
}
