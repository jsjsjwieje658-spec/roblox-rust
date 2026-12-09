use std::path::Path;

use proptest::prelude::*;
use rbx_ipa::classify::classify_entry;
use rbx_ipa::macho::parse_macho_header;
use rbx_ipa::texture::parse_texture_header;
use rbx_ipa::SafeRelPath;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(300))]

    #[test]
    fn safe_path_never_escapes_root(raw in any::<String>()) {
        if let Ok(p) = SafeRelPath::parse(&raw) {
            prop_assert!(!p.as_str().starts_with('/'));
            prop_assert!(!p.as_str().contains('\\'));
            prop_assert!(p.components().all(|c| !c.is_empty() && c != "." && c != ".." && !c.contains(':')));
            let root = Path::new("/tmp/rbx-safe-root");
            let joined = p.join_under(root);
            prop_assert!(joined.starts_with(root));
            let reparsed = SafeRelPath::parse(p.as_str()).unwrap();
            prop_assert_eq!(reparsed, p);
        }
    }

    #[test]
    fn macho_parser_is_total_on_arbitrary_bytes(
        body in proptest::collection::vec(any::<u8>(), 0..768),
        magic in prop::option::of(prop::sample::select(vec![
            0xfeed_facfu32, 0xfeed_faceu32, 0xcafe_babeu32, 0xcafe_babfu32,
        ])),
        max_cmds in 1u32..96,
    ) {
        let mut b = body;
        if let Some(m) = magic {
            if b.len() < 4 { b.resize(4, 0); }
            if m == 0xcafe_babe || m == 0xcafe_babf {
                b[..4].copy_from_slice(&m.to_be_bytes());
            } else {
                b[..4].copy_from_slice(&m.to_le_bytes());
            }
        }
        if let Ok(info) = parse_macho_header(&b, max_cmds) {
            prop_assert!(info.slices.len() <= 32);
            for s in info.slices {
                prop_assert!(s.dependencies.len() <= 256);
                prop_assert!(s.rpaths.len() <= 32);
            }
        }
    }

    #[test]
    fn texture_parser_is_total_and_bounded(
        body in proptest::collection::vec(any::<u8>(), 0..196),
        kind in 0u8..3,
    ) {
        let mut b = match kind {
            0 => b"\xabKTX 11\xbb\r\n\x1a\n".to_vec(),
            1 => b"DDS ".to_vec(),
            _ => Vec::new(),
        };
        b.extend_from_slice(&body);
        let cap = 16 * 1024 * 1024;
        match parse_texture_header(&b, cap) {
            Ok(Some(t)) => {
                prop_assert!((1..=16).contains(&t.mip_levels));
                prop_assert!(matches!(t.faces, 1 | 6));
                if let Some(g) = t.gpu_bytes { prop_assert!(g <= cap); }
                if let Some(r) = t.rgba8_equivalent_bytes { prop_assert!(r <= cap); }
            }
            Ok(None) => prop_assert_eq!(kind, 2),
            Err(_) => {}
        }
    }

    #[test]
    fn classifier_is_deterministic(
        path in "[A-Za-z0-9_./-]{1,90}",
        prefix in proptest::collection::vec(any::<u8>(), 0..96),
    ) {
        let a = classify_entry(&path, &prefix, Some("App"));
        let b = classify_entry(&path, &prefix, Some("App"));
        prop_assert_eq!(a, b);
    }
}
