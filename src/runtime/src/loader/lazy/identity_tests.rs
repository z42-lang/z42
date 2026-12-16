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
    loader.entry_identity = Some(package("driver.zpkg", b"driver", &["pipeline.zpkg"]));
    loader.package_identities.insert(
        "pipeline.zpkg".into(),
        package("pipeline.zpkg", b"pipeline", &["emission.zpkg"]),
    );
    assert!(loader.program_content_identity().is_none());

    loader.package_identities.insert(
        "emission.zpkg".into(),
        package("emission.zpkg", b"old emission", &["pipeline.zpkg"]),
    );
    let before = loader.program_content_identity().unwrap();
    assert_eq!(loader.program_content_identity().as_deref(), Some(before.as_str()));

    loader.package_identities.insert(
        "emission.zpkg".into(),
        package("emission.zpkg", b"new emission", &["pipeline.zpkg"]),
    );
    assert_ne!(loader.program_content_identity().as_deref(), Some(before.as_str()));
}
