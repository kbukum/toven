//! Property tests for the argv and release template parsers, whose input comes
//! from untrusted repository config.

use proptest::prelude::*;
use rskit_version::semver::Version;
use toven_model::{EcosystemId, Module, ModuleRef, RepoPath};

use super::{CommandTemplate, ReleaseTemplate};

fn words() -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec(any::<String>(), 0..6)
}

/// Text that the template grammar reads as one literal.
fn literal() -> impl Strategy<Value = String> {
    "[^{}]{0,16}"
}

fn module() -> Module {
    Module::new(
        ModuleRef::new(EcosystemId::new("rust").expect("ecosystem"), "core").expect("module"),
        RepoPath::new("crates/core").expect("path"),
    )
}

proptest! {
    #[test]
    fn parsing_arbitrary_command_templates_never_panics(base in words(), selector in words()) {
        let _ = CommandTemplate::parse(&base, &selector);
    }

    #[test]
    fn passthrough_args_reach_argv_verbatim(
        program in literal(),
        passthrough in words(),
    ) {
        let base = vec![program.clone(), "{args}".to_string()];
        let template = CommandTemplate::parse(&base, &[]).expect("literal and splice parse");

        let argv = template
            .render(&passthrough, |var| unreachable!("no placeholder to resolve: {var}"))
            .expect("render");

        let mut expected = vec![program];
        expected.extend(passthrough);
        prop_assert_eq!(argv, expected);
    }

    #[test]
    fn resolved_values_are_never_re_templated(value in any::<String>()) {
        let base = vec!["{module.name}".to_string()];
        let template = CommandTemplate::parse(&base, &[]).expect("placeholder parses");

        let argv = template.render(&[], |_| Ok(value.clone())).expect("render");

        prop_assert_eq!(argv, vec![value]);
    }

    #[test]
    fn parsing_arbitrary_release_templates_never_panics(text in any::<String>()) {
        if let Ok(template) = ReleaseTemplate::parse("release.tag_format", &text) {
            let _ = template.tag_scheme(&module());
        }
    }

    #[test]
    fn a_tag_scheme_parses_the_tags_it_formats(
        prefix in literal(),
        suffix in literal(),
        major in any::<u64>(),
        minor in any::<u64>(),
        patch in any::<u64>(),
    ) {
        let text = format!("{prefix}{{version}}{suffix}");
        let scheme = ReleaseTemplate::parse("release.tag_format", &text)
            .and_then(|template| template.tag_scheme(&module()))
            .expect("a single version placeholder between literals is a valid tag format");
        let version = Version::new(major, minor, patch);

        prop_assert_eq!(scheme.parse(&scheme.format(&version)), Some(version));
    }
}
