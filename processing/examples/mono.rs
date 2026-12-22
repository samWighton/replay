//! Generate the same fixed BT.709 monochrome demonstration transform each run.
mod broadcast;
use std::io::{self, Write};

fn main() -> io::Result<()> {
    generate(io::BufWriter::new(io::stdout().lock()))
}

fn generate(out: impl Write) -> io::Result<()> {
    broadcast::write::<33>(
        out,
        "0c7f59a3-d106-4c83-9912-d9771b5d92cb",
        None,
        "monochrome demonstration",
        ["", ""],
        |[r, g, b]| [0.2126 * r + 0.7152 * g + 0.0722 * b; 3],
    )
}

#[cfg(test)]
mod tests {
    use replay_processing::clf::{Clipping, parse};

    #[test]
    fn primary_labels_follow_document_order_and_unlabelled_singletons_default_to_english() {
        let mut bytes = Vec::new();
        super::generate(&mut bytes).unwrap();
        let xml = String::from_utf8(bytes)
            .unwrap()
            .replace(
                "<Description",
                r#"<Description language="fr">Démonstration</Description><Description"#,
            )
            .replace(
                "<Info>",
                r#"<InputDescriptor>BT.709</InputDescriptor>
            <OutputDescriptor language="de">Monochrom</OutputDescriptor>
            <OutputDescriptor language="en-AU">Monochrome</OutputDescriptor>
            <Info><Keywords>Test, Display-light</Keywords>"#,
            );
        let t = parse(&xml).unwrap();
        assert_eq!(t.description(), Some("Démonstration"));
        let labels = t.labels();
        assert_eq!(labels["description"]["language"], "fr");
        assert_eq!(labels["input_descriptor"]["language"], "en");
        assert_eq!(labels["output_descriptor"]["text"], "Monochrom");
        assert_eq!(labels["keywords"]["text"], "Test, Display-light");
        for lang in ["fr", "en", "de", "en-AU"] {
            assert!(parse(&xml.replace(&format!(" language=\"{lang}\""), "")).is_err());
        }
        assert!(parse(&xml.replace("en-AU", "en--AU")).is_err());
        assert!(parse(&xml.replace("Démonstration", " ")).is_err());
    }

    #[test]
    fn monochrome_fixture_and_unsupported_variants() {
        let mut bytes = Vec::new();
        super::generate(&mut bytes).unwrap();
        let xml = String::from_utf8(bytes).unwrap();
        let t = parse(&xml).unwrap();
        assert!(t.has_uuid_syntax());
        assert!(t.inverse_of.is_none());
        let scoped = xml.replace(
            "<b:ColorPrimaries>",
            r#"<b:ColorPrimaries scope="http://www.smpte-ra.org/reg/400/2012">"#,
        );
        assert!(parse(&scoped).is_ok());
        assert!(parse(&scoped.replace("/reg/400/2012", "/reg/unknown")).is_err());
        let unlabelled = xml.replace("urn:uuid:0c7f59a3-d106-4c83-9912-d9771b5d92cb", "old-name");
        assert!(!parse(&unlabelled).unwrap().has_uuid_syntax());
        assert_eq!(t.clipping, Clipping::SdiClip);
        assert_eq!(t.apply([1., 0., 0.]), [0.2126; 3]);
        assert_eq!(t.apply([0., 0., 1.]), [0.0722; 3]);
        for (from, to) in [
            ("tetrahedral", "trilinear"),
            ("LUT33", "LUT65"),
            ("CodingEquations_ITU709", "CodingEquations_ITU2020"),
            ("0.06256109481915934", "0.000000"),
            ("0.00000000", "NaN"),
            ("</Array>", "0 </Array>"),
            ("<LUT3D", "<Matrix/><LUT3D"),
            (
                "</b:OutputCharacteristics>",
                "<b:Extra/></b:OutputCharacteristics>",
            ),
        ] {
            assert!(parse(&xml.replacen(from, to, 1)).is_err(), "accepted {to}");
        }
    }
}
