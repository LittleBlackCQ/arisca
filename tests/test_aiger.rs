use arisca::{
    aiger::AigerParser,
    config::Config,
};
use clap::Parser;

#[test]
fn imports_aag_with_forward_references() {
    let cfg = Config::parse_from([
        "arisca",
        "aiger/examples/halfadder.aag",
        "--spec",
        "[1]+[1]",
    ]);
    assert!(arisca::run(cfg).unwrap().is_zero());
}

#[test]
fn rejects_latches_during_import() {
    let error = AigerParser::from_aig("aiger/examples/toggle.aag").unwrap_err();
    assert!(
        error.contains("unsupported features: latches (1)"),
        "{error}"
    );
}

#[test]
fn constant_outputs_use_boolean_values() {
    for (path, spec) in [
        ("aiger/examples/false.aag", "0"),
        ("aiger/examples/true.aag", "1"),
    ] {
        let cfg = Config::parse_from(["arisca", path, "--spec", spec]);
        assert!(arisca::run(cfg).unwrap().is_zero(), "{path}");
    }
}
