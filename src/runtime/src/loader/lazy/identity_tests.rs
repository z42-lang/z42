use super::*;

fn package(file: &str, content: &[u8], dependencies: &[&str]) -> PackageIdentity {
    PackageIdentity {
        file: file.into(),
        digest: crate::loader::content_id(content),
        dependencies: dependencies.iter().copied().map(str::to_owned).collect(),
    }
}

#[test]
fn identity_includes_transitive_package_content() {
    let mut loader = LazyLoader::new(vec![], 0, vec![], vec![]);
    loader.entry_identity = Some(package("driver.zbin", b"driver", &["pipeline.zbin"]));
    loader.package_identities.insert(
        "pipeline.zbin".into(),
        package("pipeline.zbin", b"pipeline", &["emission.zbin"]),
    );
    assert!(loader.program_content_identity().is_none());

    loader.package_identities.insert(
        "emission.zbin".into(),
        package("emission.zbin", b"old emission", &["pipeline.zbin"]),
    );
    let before = loader.program_content_identity().unwrap();
    assert_eq!(loader.program_content_identity().as_deref(), Some(before.as_str()));

    loader.package_identities.insert(
        "emission.zbin".into(),
        package("emission.zbin", b"new emission", &["pipeline.zbin"]),
    );
    assert_ne!(loader.program_content_identity().as_deref(), Some(before.as_str()));
}
