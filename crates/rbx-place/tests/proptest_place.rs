use proptest::prelude::*;
use rbx_ipa::SafeRelPath;
use rbx_place::{
    classify_script_bytes, detect_format, scan_binary_container, scan_binary_strings,
    ContainerLimits, ContentIndex, ContentUri, PlaceFormat, PlaceLimits, ResolutionStatus,
    ScriptPayloadKind,
};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(250))]

    #[test]
    fn script_classifier_is_total_and_bytecode_never_plain_text(bytes in proptest::collection::vec(any::<u8>(), 0..256)) {
        let k = classify_script_bytes(&bytes);
        if bytes.is_empty() {
            prop_assert_eq!(k, ScriptPayloadKind::Empty);
        }
        if k == ScriptPayloadKind::PlainLuau {
            let s = std::str::from_utf8(&bytes).unwrap();
            prop_assert!(!s.contains('\0'));
        }
        if k == ScriptPayloadKind::LuauBytecodeLike {
            prop_assert!(!bytes.is_empty());
            prop_assert!((1..=6).contains(&bytes[0]));
        }
    }

    #[test]
    fn content_uri_parser_and_local_resolver_never_escape_roots(
        segments in proptest::collection::vec("[A-Za-z0-9_. -]{1,16}", 0..5),
        scheme in prop_oneof![Just("rbxasset://"), Just("rbxlocal://"), Just("rbxassetid://"), Just("rbxgameasset://"), Just("rbxthumb://")],
        traversal in any::<bool>(),
    ) {
        let mut idx = ContentIndex::new();
        idx.insert(&SafeRelPath::parse("content/textures/shared.png").unwrap());
        idx.insert(&SafeRelPath::parse("ExtraContent/models/ring.rbxm").unwrap());
        let mut path = segments.join("/");
        if traversal {
            path = format!("../{path}");
        }
        let raw = format!("{scheme}{path}");
        let r = idx.resolve(&raw);
        if let Some(hit) = &r.matched_relative_path {
            prop_assert!(SafeRelPath::parse(hit).is_ok());
            prop_assert!(!hit.starts_with('/') && !hit.contains(".."));
        }
        match &r.uri {
            ContentUri::LocalRbxAsset { .. } | ContentUri::LocalAlias { .. } => {
                if traversal && r.status == ResolutionStatus::Found {
                    // Only acceptable if the path itself was still a valid non-escaping name
                    // (e.g. literal "..foo" component), never an actual ".." segment.
                    let p = match &r.uri {
                        ContentUri::LocalRbxAsset { path } | ContentUri::LocalAlias { path } => path,
                        _ => unreachable!(),
                    };
                    prop_assert!(!p.split('/').any(|c| c == ".."));
                }
            }
            ContentUri::RemoteAssetId { .. } | ContentUri::GameAsset { .. } | ContentUri::Thumbnail { .. } => {
                prop_assert!(r.matched_relative_path.is_none());
            }
            _ => {}
        }
    }

    #[test]
    fn truncated_binary_containers_are_rejected_without_panic(
        seed in 0u8..=255,
        cut_pct in 0u16..100,
    ) {
        let mut body = vec![seed; 64];
        body[0..4].copy_from_slice(&0u32.to_le_bytes());
        body[4..8].copy_from_slice(&2u32.to_le_bytes());
        // two 16-byte hashes + len=0 entries
        body[8..12].copy_from_slice(&0u32.to_le_bytes());
        body[28..32].copy_from_slice(&0u32.to_le_bytes());
        let comp = lz4_flex::block::compress(&body);
        let mut file = Vec::from(rbx_ipa::RBXM_BINARY_MAGIC.as_slice());
        file.extend_from_slice(&0u16.to_le_bytes());
        file.extend_from_slice(&1i32.to_le_bytes());
        file.extend_from_slice(&2i32.to_le_bytes());
        file.extend_from_slice(&[0u8; 8]);
        file.extend_from_slice(b"SSTR");
        file.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        file.extend_from_slice(&(body.len() as u32).to_le_bytes());
        file.extend_from_slice(&0u32.to_le_bytes());
        file.extend_from_slice(&comp);
        file.extend_from_slice(b"END\0");
        file.extend_from_slice(&0u32.to_le_bytes());
        file.extend_from_slice(&9u32.to_le_bytes());
        file.extend_from_slice(&0u32.to_le_bytes());
        file.extend_from_slice(b"</roblox>");
        prop_assert_eq!(detect_format(&file).unwrap(), PlaceFormat::Binary);

        let sstr_end = 32 + 16 + comp.len();
        let cut = file.len() * usize::from(cut_pct) / 100;
        let sub = &file[..cut];
        let lim = PlaceLimits::default();
        if cut < file.len() && cut != sstr_end && cut != 32 {
            prop_assert!(scan_binary_container(sub, &ContainerLimits::default()).is_err(), "cut={cut} sstr_end={sstr_end} len={}", file.len());
        }
        let _ = scan_binary_strings(sub, &lim);
    }

    #[test]
    fn mutated_container_never_panics(
        mut bytes in proptest::collection::vec(any::<u8>(), 0..192),
        flips in proptest::collection::vec((0usize..192, any::<u8>()), 0..8),
    ) {
        if bytes.len() >= 32 {
            bytes[..14].copy_from_slice(rbx_ipa::RBXM_BINARY_MAGIC);
            bytes[14..16].copy_from_slice(&0u16.to_le_bytes());
        }
        for (i, b) in flips {
            if let Some(slot) = bytes.get_mut(i) {
                *slot = b;
            }
        }
        let lim = PlaceLimits {
            max_file_bytes: 1024,
            ..PlaceLimits::default()
        };
        let _ = scan_binary_container(&bytes, &lim.container);
        let _ = scan_binary_strings(&bytes, &lim);
        let _ = rbx_place::load_place_bytes("fuzz", &bytes, &lim, rbx_place::PlaceLoadOptions::default());
    }
}
