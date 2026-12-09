use std::io::{Cursor, Write};
use std::path::Path;

use rbx_ipa::{
    build_export_plan, execute_export_plan, inspect_path, inspect_reader, AssetKind, EntryReport,
    ExportItem, ExportPolicy, InspectLimits, InspectOptions, IpaError, ReuseTier, SafeRelPath,
    RBXM_BINARY_MAGIC,
};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn arm64_macho(filetype: u32, cryptid: u32, dep: &str) -> Vec<u8> {
    let padded = (24 + dep.len() + 1 + 7) & !7;
    let mut cmds = Vec::new();
    cmds.extend_from_slice(&0x0cu32.to_le_bytes());
    cmds.extend_from_slice(&(padded as u32).to_le_bytes());
    cmds.extend_from_slice(&24u32.to_le_bytes());
    cmds.extend_from_slice(&[0; 12]);
    cmds.extend_from_slice(dep.as_bytes());
    cmds.resize(padded, 0);
    for v in [0x2cu32, 24, 0x1000, 0x2000, cryptid, 0] {
        cmds.extend_from_slice(&v.to_le_bytes());
    }
    for v in [0x32u32, 24, 2, 14 << 16, (26 << 16) | (2 << 8), 0] {
        cmds.extend_from_slice(&v.to_le_bytes());
    }
    let mut b = Vec::new();
    for v in [
        0xfeed_facfu32,
        0x0100_000c,
        0,
        filetype,
        3,
        cmds.len() as u32,
        0x0020_0000,
        0,
    ] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(&cmds);
    b
}

fn ktx1(w: u32, h: u32, mips: u32, internal: u32, payload: usize) -> Vec<u8> {
    let mut b = Vec::from(&b"\xabKTX 11\xbb\r\n\x1a\n"[..]);
    for v in [
        0x0403_0201,
        0,
        1,
        0,
        internal,
        0x1908,
        w,
        h,
        0,
        0,
        1,
        mips,
        0,
    ] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.resize(64 + payload, 0);
    b
}

fn dds(w: u32, h: u32, mips: u32, fourcc: &[u8; 4]) -> Vec<u8> {
    let mut b = vec![0u8; 128 + 8_000];
    b[0..4].copy_from_slice(b"DDS ");
    b[4..8].copy_from_slice(&124u32.to_le_bytes());
    b[12..16].copy_from_slice(&h.to_le_bytes());
    b[16..20].copy_from_slice(&w.to_le_bytes());
    b[28..32].copy_from_slice(&mips.to_le_bytes());
    b[76..80].copy_from_slice(&32u32.to_le_bytes());
    b[80..84].copy_from_slice(&4u32.to_le_bytes());
    b[84..88].copy_from_slice(fourcc);
    b
}

const PLIST: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.roblox.robloxmobile</string>
<key>CFBundleExecutable</key><string>Demo</string>
<key>CFBundleShortVersionString</key><string>2.748.1526</string>
<key>MinimumOSVersion</key><string>14.0</string>
<key>UIRequiredDeviceCapabilities</key><array><string>arm64</string></array>
</dict></plist>"#;

fn put(w: &mut ZipWriter<Cursor<Vec<u8>>>, name: &str, bytes: &[u8], method: CompressionMethod) {
    w.start_file(
        name,
        SimpleFileOptions::default().compression_method(method),
    )
    .unwrap();
    w.write_all(bytes).unwrap();
}

fn synthetic_ipa() -> Vec<u8> {
    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    put(
        &mut w,
        "Payload/Demo.app/Info.plist",
        PLIST,
        CompressionMethod::Deflated,
    );
    put(
        &mut w,
        "Payload/Demo.app/Demo",
        &arm64_macho(2, 0, "@rpath/RobloxLib.framework/RobloxLib"),
        CompressionMethod::Deflated,
    );
    put(
        &mut w,
        "Payload/Demo.app/Frameworks/RobloxLib.framework/RobloxLib",
        &arm64_macho(6, 0, "@rpath/RobloxLib.framework/RobloxLib"),
        CompressionMethod::Deflated,
    );
    put(
        &mut w,
        "Payload/Demo.app/Frameworks/RobloxLib.framework/ios/textures/water/normal_24.ktx",
        &ktx1(256, 256, 9, 0x8C03, 21_952 + 36),
        CompressionMethod::Deflated,
    );
    put(
        &mut w,
        "Payload/Demo.app/Frameworks/RobloxLib.framework/ios/textures/sky/sky512_up.tex",
        &ktx1(1024, 1024, 11, 0x8D64, 699_064 + 44),
        CompressionMethod::Deflated,
    );
    put(
        &mut w,
        "Payload/Demo.app/Frameworks/RobloxLib.framework/content/textures/particles/a.dds",
        &dds(128, 32, 8, b"DXT5"),
        CompressionMethod::Deflated,
    );
    let mut model = Vec::from(RBXM_BINARY_MAGIC.as_slice());
    model.extend_from_slice(&[0; 24]);
    put(
        &mut w,
        "Payload/Demo.app/Frameworks/RobloxLib.framework/ExtraContent/models/Licenses/Licenses.rbxm",
        &model,
        CompressionMethod::Stored,
    );
    put(
        &mut w,
        "Payload/Demo.app/Frameworks/RobloxLib.framework/ExtraContent/models/InExperience/InExperience.rbxm",
        &model,
        CompressionMethod::Stored,
    );
    put(
        &mut w,
        "Payload/Demo.app/Frameworks/RobloxLib.framework/shaders/shaders_metal_ios.pack",
        b"RBXS\x0b\x00\x01\x00fake",
        CompressionMethod::Stored,
    );
    put(
        &mut w,
        "Payload/Demo.app/Frameworks/RobloxLib.framework/content/fonts/Ubuntu-Regular.ttf",
        &[0, 1, 0, 0, 1, 2, 3, 4],
        CompressionMethod::Stored,
    );
    put(
        &mut w,
        "Payload/Demo.app/Frameworks/RobloxLib.framework/ExtraContent/textures/ui/icon.png",
        b"\x89PNG\r\n\x1a\nrest",
        CompressionMethod::Stored,
    );
    put(
        &mut w,
        "Payload/Demo.app/Frameworks/RobloxLib.framework/ExtraContent/translations/CoreScriptLocalization.csv",
        b"key,en,vi\nHello,Hello,Xin chao\n",
        CompressionMethod::Deflated,
    );
    put(
        &mut w,
        "Payload/Demo.app/Frameworks/RobloxLib.framework/content/avatar/scripts/anim.lua",
        b"local Character = script.Parent\nreturn Character\n",
        CompressionMethod::Deflated,
    );
    put(
        &mut w,
        "Payload/Demo.app/_CodeSignature/CodeResources",
        b"<plist><dict/></plist>",
        CompressionMethod::Stored,
    );
    put(
        &mut w,
        "Payload/Demo.app/README.md",
        b"# Untrusted bundled doc\n",
        CompressionMethod::Stored,
    );
    w.add_directory("Payload/Demo.app/EmptyDir", SimpleFileOptions::default())
        .unwrap();
    w.finish().unwrap().into_inner()
}

#[test]
fn inventory_classifies_and_conserves_totals() {
    let bytes = synthetic_ipa();
    let report = inspect_reader(
        Cursor::new(bytes),
        "memory://synthetic.ipa",
        &InspectLimits::default(),
        InspectOptions::default(),
    )
    .unwrap();

    assert_eq!(report.file_count, 15);
    assert_eq!(report.directory_entries, 1);
    let info = report.app_info.as_ref().unwrap();
    assert_eq!(info.short_version.as_deref(), Some("2.748.1526"));
    assert_eq!(info.minimum_os_version.as_deref(), Some("14.0"));
    assert_eq!(report.app_bundle_path.as_deref(), Some("Payload/Demo.app"));
    assert_eq!(report.macho.len(), 2);
    assert_eq!(report.texture_totals.parsed_textures, 3);
    assert_eq!(report.texture_totals.block_compressed_textures, 3);
    assert!(report.texture_totals.bytes_saved_vs_rgba8 > 2_000_000);

    let sum_kind: usize = report.by_kind.values().map(|r| r.files).sum();
    let sum_reuse: usize = report.by_reuse.values().map(|r| r.files).sum();
    let sum_group: usize = report.by_group.values().map(|r| r.files).sum();
    assert_eq!(sum_kind, report.file_count);
    assert_eq!(sum_reuse, report.file_count);
    assert_eq!(sum_group, report.file_count);
    let sum_bytes: u64 = report.by_group.values().map(|r| r.uncompressed_bytes).sum();
    assert_eq!(sum_bytes, report.total_uncompressed);

    for e in &report.entries {
        if e.reuse.is_data_exportable() {
            assert_eq!(e.blake3.as_ref().map(|h| h.len()), Some(64), "{}", e.path);
        } else {
            assert!(e.blake3.is_none(), "{}", e.path);
        }
    }
    assert!(report
        .observations
        .iter()
        .any(|o| o.code == "decrypted_macho"));
    assert!(report.observations.iter().any(|o| o.code == "arm64_only"));
    assert!(report
        .observations
        .iter()
        .any(|o| o.code == "bundled_internal_doc"));
    assert!(report
        .observations
        .iter()
        .any(|o| o.detail.contains("@rpath/RobloxLib.framework/RobloxLib")));
}

#[test]
fn rejects_unsafe_paths_symlinks_duplicates_and_special_modes() {
    for bad in [
        "../escape",
        "Payload/../../escape",
        "/absolute",
        "Payload\\..\\escape",
        "C:/drive",
        "Payload/Demo.app/NUL.txt",
        "Payload/Demo.app/bad\0name",
    ] {
        let placeholder = "Z".repeat(bad.len());
        let mut w = ZipWriter::new(Cursor::new(Vec::new()));
        put(&mut w, &placeholder, b"x", CompressionMethod::Stored);
        let mut zip = w.finish().unwrap().into_inner();
        for (sig, name_off) in [(b"PK\x03\x04", 30usize), (b"PK\x01\x02", 46usize)] {
            let mut patched = 0;
            for i in 0..zip.len().saturating_sub(name_off + bad.len()) {
                if zip[i..i + 4] == *sig
                    && zip[i + name_off..i + name_off + bad.len()] == *placeholder.as_bytes()
                {
                    zip[i + name_off..i + name_off + bad.len()].copy_from_slice(bad.as_bytes());
                    patched += 1;
                }
            }
            assert_eq!(patched, 1, "patch {bad:?}");
        }
        let err = inspect_reader(
            Cursor::new(zip),
            "bad",
            &InspectLimits::default(),
            InspectOptions::default(),
        )
        .unwrap_err();
        assert!(matches!(err, IpaError::UnsafePath { .. }), "{bad}: {err:?}");
    }

    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    w.add_symlink(
        "Payload/Demo.app/link.ttf",
        "../../outside",
        SimpleFileOptions::default(),
    )
    .unwrap();
    let zip = w.finish().unwrap().into_inner();
    assert!(matches!(
        inspect_reader(
            Cursor::new(zip),
            "sym",
            &InspectLimits::default(),
            InspectOptions::default()
        ),
        Err(IpaError::Symlink(_))
    ));

    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    put(
        &mut w,
        "Payload/Demo.app/a",
        b"1",
        CompressionMethod::Stored,
    );
    put(
        &mut w,
        "Payload/Demo.app/b",
        b"2",
        CompressionMethod::Stored,
    );
    let mut zip = w.finish().unwrap().into_inner();
    for (sig, name_off) in [(b"PK\x03\x04", 30usize), (b"PK\x01\x02", 46usize)] {
        for i in 0..zip.len().saturating_sub(name_off + 18) {
            if &zip[i..i + 4] == sig
                && &zip[i + name_off..i + name_off + 18] == b"Payload/Demo.app/b"
            {
                zip[i + name_off + 17] = b'a';
            }
        }
    }
    // zip 4.6 either rejects or collapses exact-name central-directory duplicates
    // before exposing entries; our preflight guards duplicates whenever exposed,
    // and file-vs-ancestor conflicts (tested below) always fail closed.
    match inspect_reader(
        Cursor::new(zip),
        "dup",
        &InspectLimits::default(),
        InspectOptions::default(),
    ) {
        Err(IpaError::DuplicateEntry(_)) | Err(IpaError::Zip { .. }) => {}
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(rep) => {
            let unique: std::collections::BTreeSet<_> =
                rep.entries.iter().map(|e| &e.path).collect();
            assert_eq!(unique.len(), rep.entries.len());
        }
    }

    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    put(
        &mut w,
        "Payload/Demo.app/a",
        b"1",
        CompressionMethod::Stored,
    );
    put(
        &mut w,
        "Payload/Demo.app/a/b",
        b"2",
        CompressionMethod::Stored,
    );
    let zip = w.finish().unwrap().into_inner();
    assert!(matches!(
        inspect_reader(
            Cursor::new(zip),
            "anc",
            &InspectLimits::default(),
            InspectOptions::default()
        ),
        Err(IpaError::DuplicateEntry(_))
    ));

    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    put(
        &mut w,
        "Payload/Demo.app/fifo",
        b"x",
        CompressionMethod::Stored,
    );
    let mut zip = w.finish().unwrap().into_inner();
    for i in 0..zip.len().saturating_sub(46) {
        if &zip[i..i + 4] == b"PK\x01\x02" {
            zip[i + 4..i + 6].copy_from_slice(&((3u16 << 8) | 20).to_le_bytes()); // made by UNIX
            zip[i + 38..i + 42].copy_from_slice(&((0o010644u32) << 16).to_le_bytes());
            // S_IFIFO
        }
    }
    assert!(matches!(
        inspect_reader(
            Cursor::new(zip),
            "fifo",
            &InspectLimits::default(),
            InspectOptions::default()
        ),
        Err(IpaError::UnsafePath { .. })
    ));
}

#[test]
fn enforces_entry_count_and_byte_caps() {
    let zip = synthetic_ipa();
    let limits = InspectLimits {
        max_entries: 3,
        ..InspectLimits::default()
    };
    assert!(matches!(
        inspect_reader(
            Cursor::new(zip.clone()),
            "n",
            &limits,
            InspectOptions::default()
        ),
        Err(IpaError::LimitExceeded {
            limit: "max_entries",
            ..
        })
    ));
    let limits = InspectLimits {
        max_total_uncompressed: 1_000,
        ..InspectLimits::default()
    };
    assert!(matches!(
        inspect_reader(
            Cursor::new(zip.clone()),
            "t",
            &limits,
            InspectOptions::default()
        ),
        Err(IpaError::LimitExceeded {
            limit: "max_total_uncompressed",
            ..
        })
    ));
    let limits = InspectLimits {
        max_entry_uncompressed: 500,
        ..InspectLimits::default()
    };
    assert!(matches!(
        inspect_reader(Cursor::new(zip), "e", &limits, InspectOptions::default()),
        Err(IpaError::LimitExceeded {
            limit: "max_entry_uncompressed",
            ..
        })
    ));
}

fn patch_u32_all(zip: &mut [u8], sig: &[u8; 4], off: usize, val: u32) {
    let mut i = 0;
    while i + 4 + off + 4 <= zip.len() {
        if &zip[i..i + 4] == sig {
            zip[i + off..i + off + 4].copy_from_slice(&val.to_le_bytes());
        }
        i += 1;
    }
}

#[test]
fn detects_declared_compression_bomb_before_inflating() {
    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    put(
        &mut w,
        "Payload/Demo.app/big.bin",
        &vec![0u8; 64 * 1024],
        CompressionMethod::Deflated,
    );
    let mut zip = w.finish().unwrap().into_inner();
    let comp = 90u32;
    let fake_uncomp = 4u32 * 1024 * 1024;
    // Local: comp@18, uncomp@22. Central: comp@20, uncomp@24.
    patch_u32_all(&mut zip, b"PK\x03\x04", 18, comp);
    patch_u32_all(&mut zip, b"PK\x03\x04", 22, fake_uncomp);
    patch_u32_all(&mut zip, b"PK\x01\x02", 20, comp);
    patch_u32_all(&mut zip, b"PK\x01\x02", 24, fake_uncomp);

    let limits = InspectLimits::default();
    assert!(matches!(
        inspect_reader(
            Cursor::new(zip.clone()),
            "bomb",
            &limits,
            InspectOptions::default()
        ),
        Err(IpaError::CompressionBomb { .. }) | Err(IpaError::LimitExceeded { .. })
    ));

    let permissive = InspectLimits {
        reject_compression_bombs: false,
        max_compression_ratio: 10,
        ..InspectLimits::default()
    };
    let opts = InspectOptions {
        hash_data_files: false,
        hash_archive: false,
        include_entries: true,
    };
    // Even if accepted with a warning, only max_header_read bytes are ever inflated.
    if let Ok(rep) = inspect_reader(Cursor::new(zip), "bomb-warn", &permissive, opts) {
        assert!(rep.warnings.iter().any(|w| w.contains("compression ratio")));
    }
}

#[test]
fn export_plan_is_data_only_dry_run_safe_and_non_executable() {
    let dir = tempfile::tempdir().unwrap();
    let ipa = dir.path().join("app.ipa");
    std::fs::write(&ipa, synthetic_ipa()).unwrap();
    let report = inspect_path(&ipa, &InspectLimits::default(), InspectOptions::default()).unwrap();
    let plan = build_export_plan(&report, &ExportPolicy::default()).unwrap();

    assert!(plan.total_files >= 8);
    assert_eq!(plan.excluded_native_code_files, 2);
    assert_eq!(plan.excluded_packaging_files, 1);
    assert!(plan.items.iter().all(|i| i.kind != AssetKind::EngineBinary));
    assert!(plan
        .items
        .iter()
        .all(|i| i.kind != AssetKind::CodeSignature));
    assert!(plan.items.iter().all(|i| i.kind != AssetKind::ShaderPack));
    assert!(plan
        .items
        .iter()
        .any(|i| i.kind == AssetKind::ModelBinary && i.reuse == ReuseTier::EngineBound));

    let dry_dest = dir.path().join("dry");
    let dry = execute_export_plan(&ipa, &plan, &dry_dest, false, true).unwrap();
    assert!(dry.dry_run);
    assert_eq!(dry.files_verified, plan.total_files);
    assert_eq!(dry.files_written, 0);
    assert!(!dry_dest.exists(), "dry-run must not create directories");

    let dest = dir.path().join("out");
    let applied = execute_export_plan(&ipa, &plan, &dest, false, false).unwrap();
    assert_eq!(applied.files_written, plan.total_files);
    assert_eq!(applied.bytes_written, plan.total_bytes);
    assert!(!dest.join("Payload/Demo.app/Demo").exists());
    assert!(!dest
        .join("Payload/Demo.app/Frameworks/RobloxLib.framework/RobloxLib")
        .exists());
    assert!(!dest
        .join("Payload/Demo.app/_CodeSignature/CodeResources")
        .exists());
    assert!(!dest.join("Payload/Demo.app/README.md").exists());
    let csv = dest.join("Payload/Demo.app/Frameworks/RobloxLib.framework/ExtraContent/translations/CoreScriptLocalization.csv");
    assert!(std::fs::read_to_string(&csv).unwrap().contains("Xin chao"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for item in &plan.items {
            let mode = std::fs::metadata(item.path.join_under(&dest))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0, "no exec bits on {}", item.path);
        }
    }

    // Refuse accidental second overwrite, allow explicit overwrite.
    assert!(matches!(
        execute_export_plan(&ipa, &plan, &dest, false, false),
        Err(IpaError::Destination { .. })
    ));
    assert!(execute_export_plan(&ipa, &plan, &dest, true, false).is_ok());

    // Byte cap on plan.
    let tight = ExportPolicy {
        max_total_bytes: 1_000,
        ..ExportPolicy::default()
    };
    assert!(matches!(
        build_export_plan(&report, &tight),
        Err(IpaError::LimitExceeded { .. })
    ));

    // Tampered digest or CRC is detected before trusting content.
    let mut bad = plan.clone();
    bad.items[0].blake3 = Some("00".repeat(32));
    assert!(matches!(
        execute_export_plan(&ipa, &bad, dir.path().join("tampered"), false, true),
        Err(IpaError::PlanMismatch { .. })
    ));

    let mut forged = plan.clone();
    forged.items.push(ExportItem {
        path: SafeRelPath::parse("Payload/Demo.app/Demo").unwrap(),
        uncompressed_size: 10,
        crc32: "00000000".into(),
        blake3: None,
        kind: AssetKind::EngineBinary,
        reuse: ReuseTier::NativeCode,
        note: "forged".into(),
    });
    assert!(matches!(
        execute_export_plan(&ipa, &forged, dir.path().join("forged"), false, true),
        Err(IpaError::PlanMismatch { .. })
    ));
}

#[cfg(unix)]
#[test]
fn export_refuses_symlinked_ancestor_directories() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let ipa = dir.path().join("app.ipa");
    std::fs::write(&ipa, synthetic_ipa()).unwrap();
    let report = inspect_path(&ipa, &InspectLimits::default(), InspectOptions::default()).unwrap();
    let plan = build_export_plan(&report, &ExportPolicy::default()).unwrap();

    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let dest = dir.path().join("dest");
    std::fs::create_dir_all(dest.join("Payload/Demo.app")).unwrap();
    let app = dest.join("Payload/Demo.app").canonicalize().unwrap();
    symlink(&outside, app.join("Frameworks")).unwrap();

    assert!(matches!(
        execute_export_plan(&ipa, &plan, &dest, true, false),
        Err(IpaError::Destination { .. })
    ));
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    assert!(!Path::new(&outside.display().to_string())
        .join("RobloxLib.framework")
        .exists());
}

#[test]
fn entry_report_serde_roundtrip_keeps_validated_path() {
    let e = EntryReport {
        path: SafeRelPath::parse("Payload/A.app/a.png").unwrap(),
        uncompressed_size: 1,
        compressed_size: 1,
        compression: "Stored".into(),
        crc32: "00000000".into(),
        group: "a.png (file)".into(),
        kind: AssetKind::ImagePng,
        reuse: ReuseTier::DirectAsset,
        reason: "test".into(),
        format_detail: None,
        texture: None,
        blake3: None,
    };
    let json = serde_json::to_string(&e).unwrap();
    let back: EntryReport = serde_json::from_str(&json).unwrap();
    assert_eq!(back.path, e.path);
    let evil = json.replace("Payload/A.app/a.png", "../evil");
    assert!(serde_json::from_str::<EntryReport>(&evil).is_err());
}

#[test]
fn accepts_repacker_directory_entries_with_regular_mode_but_still_rejects_fifo() {
    let mut buf = Vec::new();
    {
        let mut w = zip::ZipWriter::new(Cursor::new(&mut buf));
        let opt = SimpleFileOptions::default();
        w.start_file("Payload/Demo.app/Info.plist", opt).unwrap();
        w.write_all(b"<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleExecutable</key><string>Demo</string></dict></plist>").unwrap();
        // Directory entry (`name/` + zero size) deliberately stamped S_IFREG|0755 in central dir.
        w.add_directory("Payload/Demo.app/content/", opt).unwrap();
        w.start_file("Payload/Demo.app/content/a.txt", opt).unwrap();
        w.write_all(b"hello").unwrap();
        w.finish().unwrap();
    }
    let cd = buf.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
    let name_len = u16::from_le_bytes([buf[cd + 28], buf[cd + 29]]) as usize;
    let extra_len = u16::from_le_bytes([buf[cd + 30], buf[cd + 31]]) as usize;
    let comment_len = u16::from_le_bytes([buf[cd + 32], buf[cd + 33]]) as usize;
    let cd2 = cd + 46 + name_len + extra_len + comment_len;
    assert_eq!(&buf[cd2..cd2 + 4], b"PK\x01\x02");
    buf[cd2 + 20..cd2 + 22].copy_from_slice(&((3u16 << 8) | 20).to_le_bytes());
    buf[cd2 + 38..cd2 + 42].copy_from_slice(&(0o100755u32 << 16).to_le_bytes());

    let rep = inspect_reader(
        Cursor::new(buf),
        "repack.ipa",
        &InspectLimits::default(),
        InspectOptions::default(),
    )
    .unwrap();
    assert!(rep.directory_entries >= 1);
    assert!(rep.warnings.iter().any(|w| w.contains("S_IFREG unix mode")));
}
