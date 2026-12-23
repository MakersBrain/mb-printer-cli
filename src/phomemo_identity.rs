// SPDX-License-Identifier: AGPL-3.0-or-later
//! Phomemo serial-prefix identity derived from PrintMaster 5.21.1's device
//! catalogue using the supported-model mapping in the SDK import script.

const PREFIX_GROUPS: &[(&[&str], &str)] = &[
    (
        &["Q294", "Q295", "Q574", "Q695", "Q732", "Q772", "Q846"],
        "a30",
    ),
    (
        &[
            "MIHP", "Q018", "Q036", "Q040", "Q046", "Q048", "Q049", "Q050", "Q069", "Q083", "Q092",
            "Q093", "Q097", "Q099", "Q107", "Q109", "Q110", "Q111", "Q125", "Q126", "Q135", "Q136",
            "Q138", "Q139", "Q149", "Q150", "Q159", "Q162", "Q168", "Q172", "Q183", "Q189", "Q223",
            "Q455", "Q457", "Q518", "Q543", "Q587", "Q601", "Q628", "Q694", "Q760", "Q805",
        ],
        "d-series",
    ),
    (
        &[
            "M002", "Q002", "Q011", "Q026", "Q034", "Q119", "Q192", "Q199", "Q450", "Q467", "Q468",
        ],
        "m110",
    ),
    (&["Q522", "Q759", "Q811"], "m110s"),
    (
        &["Q006", "Q086", "Q104", "Q121", "Q156", "Q197", "Q452"],
        "m200",
    ),
    (&["Q054", "Q058", "Q155", "Q198", "Q453", "Q584"], "m220"),
    (
        &[
            "Q218", "Q420", "Q421", "Q454", "Q523", "Q525", "Q526", "Q554", "Q555", "Q632", "Q633",
            "Q765", "Q766", "Q825", "Q827",
        ],
        "m221",
    ),
    (
        &[
            "Q037", "Q090", "Q091", "Q094", "Q112", "Q113", "Q129", "Q245", "Q534",
        ],
        "p12",
    ),
];

/// Resolve a catalogue prefix at the start of a printer serial.
pub fn model_for_serial(serial: &str) -> Option<&'static str> {
    let serial = serial.trim().to_ascii_uppercase();
    PREFIX_GROUPS.iter().find_map(|(prefixes, model)| {
        prefixes
            .iter()
            .any(|prefix| serial.starts_with(prefix))
            .then_some(*model)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_printmaster_serial_prefixes() {
        assert_eq!(model_for_serial("Q199G4130440005"), Some("m110"));
        assert_eq!(model_for_serial("q522-rest"), Some("m110s"));
        assert_eq!(model_for_serial("unlisted"), None);
    }
}
