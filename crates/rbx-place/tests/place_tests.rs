use std::io::Read;

use rbx_dom_weak::{types::Variant, InstanceBuilder, WeakDom};
use rbx_place::{
    detect_format, evaluate_low_spec_fit, load_place_bytes, BytecodePolicy, ContentIndex,
    FitVerdict, PlaceFormat, PlaceLimits, PlaceLoadOptions, SceneComplexity,
};
use rbx_runtime::{DeviceProfile, QualitySettings};

fn sample_binary_place() -> Vec<u8> {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    let ws = dom.insert(
        root,
        InstanceBuilder::new("Workspace").with_name("Workspace"),
    );
    for i in 0..12 {
        let p = dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name(format!("P{i}"))
                .with_property("Anchored", true),
        );
        if i == 0 {
            dom.insert(p, InstanceBuilder::new("PointLight").with_name("Lamp"));
            dom.insert(
                p,
                InstanceBuilder::new("ParticleEmitter").with_name("Spark"),
            );
        }
    }
    let rs = dom.insert(
        root,
        InstanceBuilder::new("ReplicatedStorage").with_name("ReplicatedStorage"),
    );
    dom.insert(
        rs,
        InstanceBuilder::new("ModuleScript")
            .with_name("MathUtil")
            .with_property(
                "Source",
                Variant::String("local M = {}\nfunction M.twice(x: number): number\n  return x * 2\nend\nreturn M\n".into()),
            ),
    );
    let ss = dom.insert(
        root,
        InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService"),
    );
    dom.insert(
        ss,
        InstanceBuilder::new("Script")
            .with_name("Main")
            .with_property(
                "Source",
                Variant::String("local util = ...\nprint('boot')\n".into()),
            ),
    );
    let mut out = Vec::new();
    let roots = dom.root().children().to_vec();
    rbx_binary::to_writer(&mut out, &dom, &roots).unwrap();
    out
}

#[test]
fn full_place_audit_counts_scripts_content_and_low_spec_fit() {
    let bytes = sample_binary_place();
    assert_eq!(detect_format(&bytes).unwrap(), PlaceFormat::Binary);
    let loaded = load_place_bytes(
        "Demo.rbxl",
        &bytes,
        &PlaceLimits::default(),
        PlaceLoadOptions::default(),
    )
    .unwrap();
    let s = &loaded.summary;
    assert_eq!(s.stats.total_instances, 19);
    assert_eq!(s.stats.parts, 12);
    assert_eq!(s.stats.lights, 1);
    assert_eq!(s.stats.particle_emitters, 1);
    assert!(s.scripts.total_scripts >= 2);

    let dev = DeviceProfile::iphone_6s();
    let q = QualitySettings::for_device(&dev);
    let scene = SceneComplexity::from_stats(
        &s.stats,
        &s.scripts,
        s.content_refs.distinct_uris,
        Some(12 * 12),
    );
    let fit = evaluate_low_spec_fit(&scene, &dev, &q);
    // 1 dynamic light fits VeryLow (budget 1) at 1000 permille => Tight.
    assert!(matches!(fit.verdict, FitVerdict::Fits | FitVerdict::Tight));

    let br = loaded.verify_binary_roundtrip().unwrap();
    assert!(br.passed, "{br:?}");
    let xr = loaded.verify_xml_roundtrip().unwrap();
    assert!(xr.passed, "{xr:?}");

    // JSON report roundtrip contains no raw script bodies.
    let json = serde_json::to_string(s).unwrap();
    assert!(!json.contains("function M.twice"));
    let back: rbx_place::PlaceSummary = serde_json::from_str(&json).unwrap();
    assert_eq!(back.stats.total_instances, 19);
}

#[test]
fn depth_and_instance_caps_reject_pathological_trees() {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let mut cur = dom.root_ref();
    for i in 0..10 {
        cur = dom.insert(
            cur,
            InstanceBuilder::new("Folder").with_name(format!("F{i}")),
        );
    }
    let mut bytes = Vec::new();
    let roots = dom.root().children().to_vec();
    rbx_binary::to_writer(&mut bytes, &dom, &roots).unwrap();
    let lim = PlaceLimits {
        max_depth: 4,
        ..PlaceLimits::default()
    };
    let err = load_place_bytes("deep", &bytes, &lim, PlaceLoadOptions::default()).unwrap_err();
    assert!(
        matches!(
            err,
            rbx_place::PlaceError::LimitExceeded {
                limit: "max_depth",
                ..
            }
        ),
        "{err}"
    );

    let lim2 = PlaceLimits {
        max_instances: 3,
        ..PlaceLimits::default()
    };
    assert!(load_place_bytes("many", &bytes, &lim2, PlaceLoadOptions::default()).is_err());
}

#[test]
fn xml_place_with_local_content_resolves_against_index() {
    let xml = br#"<roblox version="4">
      <Item class="Part" referent="R1">
        <Properties>
          <string name="Name">Block</string>
          <bool name="Anchored">true</bool>
        </Properties>
        <Item class="Decal" referent="R3">
          <Properties>
            <string name="Name">Studs</string>
            <Content name="Texture"><url>rbxasset://textures/studs.png</url></Content>
          </Properties>
        </Item>
        <Item class="ModuleScript" referent="R2">
          <Properties>
            <string name="Name">Cfg</string>
            <ProtectedString name="Source">return 123</ProtectedString>
          </Properties>
        </Item>
      </Item>
    </roblox>"#;
    let mut idx = ContentIndex::new();
    idx.insert(&rbx_ipa::SafeRelPath::parse("content/textures/studs.png").unwrap());
    let loaded = load_place_bytes(
        "Xml.rbxm",
        xml,
        &PlaceLimits::default(),
        PlaceLoadOptions {
            content_index: Some(&idx),
            ..PlaceLoadOptions::default()
        },
    )
    .unwrap();
    assert_eq!(loaded.summary.format, PlaceFormat::Xml);
    assert_eq!(loaded.summary.stats.total_instances, 3);
    assert_eq!(loaded.summary.scripts.total_scripts, 1);
    assert_eq!(
        loaded.summary.content_refs.by_status.get("found").copied(),
        Some(1)
    );
    let u = loaded
        .script_units
        .iter()
        .find(|u| u.summary.path.ends_with("Cfg"))
        .unwrap();
    assert_eq!(u.source_text(), Some("return 123"));
    assert!(u.summary.executable_under_policy);
    assert_eq!(BytecodePolicy::default(), BytecodePolicy::RejectExecution);
}

/// Opt-in real-fixture test: `RBX_TEST_IPA=/path/to/app.ipa cargo test -p rbx-place real_ipa -- --ignored --nocapture`.
#[test]
#[ignore = "requires RBX_TEST_IPA pointing at the cached Roblox IPA"]
fn real_ipa_models_and_corescripts_are_structurally_audited() {
    let Ok(path) = std::env::var("RBX_TEST_IPA") else {
        return;
    };
    let file = std::fs::File::open(&path).unwrap();
    let mut zip = zip::ZipArchive::new(file).unwrap();
    let mut names: Vec<String> = zip
        .file_names()
        .filter(|n| n.ends_with(".rbxm") || n.ends_with(".rbxl"))
        .map(str::to_owned)
        .collect();
    names.sort();
    assert!(
        names.len() >= 25,
        "expected bundled models, got {}",
        names.len()
    );

    let mut idx = ContentIndex::new();
    for n in zip.file_names() {
        if let Some(pos) = n.find("RobloxLib.framework/") {
            let rel = &n[pos + "RobloxLib.framework/".len()..];
            if let Ok(p) = rbx_ipa::SafeRelPath::parse(rel) {
                idx.insert(&p);
            }
        }
    }

    let limits = PlaceLimits {
        max_file_bytes: 32 * 1024 * 1024,
        ..PlaceLimits::default()
    };
    let mut total_instances = 0usize;
    let mut total_scripts = 0usize;
    let mut sstr_recovered = 0usize;
    let mut xml_count = 0usize;
    for n in &names {
        let mut f = zip.by_name(n).unwrap();
        let mut buf = Vec::new();
        std::io::Read::take(&mut f, (limits.max_file_bytes + 1) as u64)
            .read_to_end(&mut buf)
            .unwrap();
        let short = n.rsplit('/').next().unwrap_or(n);
        let loaded = load_place_bytes(
            short,
            &buf,
            &limits,
            PlaceLoadOptions {
                content_index: Some(&idx),
                ..PlaceLoadOptions::default()
            },
        )
        .unwrap_or_else(|e| panic!("failed {short}: {e}"));
        total_instances += loaded.summary.stats.total_instances;
        total_scripts += loaded.summary.scripts.total_scripts;
        sstr_recovered += loaded.summary.scripts.recovered_via_sstr;
        if loaded.summary.format == PlaceFormat::Xml {
            xml_count += 1;
        }
        assert!(loaded.summary.stats.max_depth <= limits.max_depth);
    }
    eprintln!(
        "real IPA: {} models, {xml_count} XML, {total_instances} instances, {total_scripts} scripts ({sstr_recovered} via SSTR)",
        names.len()
    );
    assert_eq!(xml_count, 2);
    assert!(total_instances > 45_000, "instances={total_instances}");
    assert!(total_scripts >= 40_000, "scripts={total_scripts}");
    let _ = sstr_recovered;
}

/// Opt-in end-to-end check over the on-disk preserved `RobloxLib.framework/` tree:
/// `RBX_TEST_EXPORTED_DIR=/path/to/RobloxLib.framework cargo test -p rbx-place --test place_tests -- --ignored`
#[test]
#[ignore = "requires RBX_TEST_EXPORTED_DIR pointing at exported RobloxLib.framework"]
fn real_exported_tree_loads_models_and_preserves_paths() {
    use rbx_place::GameDataBundle;
    let Ok(root) = std::env::var("RBX_TEST_EXPORTED_DIR") else {
        eprintln!("RBX_TEST_EXPORTED_DIR not set; skipping");
        return;
    };
    let root = std::path::Path::new(&root);
    for required in ["content", "ExtraContent", "ios", "ssl"] {
        assert!(
            root.join(required).is_dir(),
            "missing original folder {required}"
        );
    }
    let bundle = GameDataBundle::from_exported_dir(root).unwrap();
    assert!(bundle.catalog.models_and_places.len() >= 31);
    let limits = PlaceLimits {
        max_file_bytes: 32 * 1024 * 1024,
        ..PlaceLimits::default()
    };
    let mut models = 0usize;
    for m in &bundle.catalog.models_and_places {
        let loaded = bundle
            .load_model(&m.relative_path, &limits, BytecodePolicy::RejectExecution)
            .unwrap_or_else(|e| panic!("{}: {e}", m.relative_path));
        assert!(loaded.summary.stats.total_instances > 0);
        models += 1;
    }
    assert!(models >= 31);
    assert!(bundle.read_file("../Info.plist", 4096).is_err());
}
