#![cfg(feature = "cli")]

use alloy_dyn_abi::{DynSolType, DynSolValue, JsonAbiExt};
use alloy_json_abi::Function;
use alloy_primitives::hex;
use std::process::{Command, Output};

fn cli(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_abi-fuzz"))
        .args(args)
        .output()
        .expect("run abi-fuzz")
}

fn success(args: &[&str]) -> String {
    let output = cli(args);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "unexpected stderr: {:?}",
        output.stderr
    );
    String::from_utf8(output.stdout).unwrap()
}

fn decode(signature: &str, output: &str) -> Vec<Vec<DynSolValue>> {
    let function = Function::parse(signature).unwrap();
    output
        .lines()
        .map(|line| {
            assert!(line.starts_with("0x"));
            let data = hex::decode(line).unwrap();
            assert_eq!(&data[..4], function.selector().as_slice());
            let values = function.abi_decode_input(&data[4..]).unwrap();
            assert_eq!(function.abi_encode_input(&values).unwrap(), data);
            for (input, value) in function.inputs.iter().zip(&values) {
                assert!(value.matches(&input.selector_type().parse::<DynSolType>().unwrap()));
            }
            values
        })
        .collect()
}

#[test]
fn help_describes_both_commands() {
    let output = success(&["--help"]);
    assert!(output.contains("generate"));
    assert!(output.contains("mutate"));
    assert!(success(&["generate", "--help"]).contains("--seed"));
    assert!(success(&["mutate", "--help"]).contains("--calldata"));
}

#[test]
fn generation_is_seeded_and_roundtrips_all_shapes() {
    let sig = "f(address,bool,uint8,int8,uint256,int256,bytes4,bytes,string,uint16[2],(bool,uint32)[],function)";
    let args = [
        "generate",
        sig,
        "--seed",
        "42",
        "--count",
        "8",
        "--max-array-len",
        "3",
        "--max-bytes-len",
        "4",
    ];
    let first = success(&args);
    assert_eq!(first, success(&args));
    assert_ne!(
        first,
        success(&["generate", sig, "--seed", "43", "--count", "8"])
    );
    let values = decode(sig, &first);
    assert_eq!(values.len(), 8);
    for args in values {
        assert!(matches!(&args[7], DynSolValue::Bytes(bytes) if bytes.len() <= 4));
        assert!(matches!(&args[8], DynSolValue::String(string) if string.chars().count() <= 4));
        assert!(matches!(&args[9], DynSolValue::FixedArray(values) if values.len() == 2));
        assert!(matches!(&args[10], DynSolValue::Array(values) if values.len() <= 3));
    }
}

#[test]
fn zero_lengths_and_zero_arguments_work() {
    let sig = "f(bytes,string,uint256[])";
    let output = success(&[
        "generate",
        sig,
        "--max-array-len",
        "0",
        "--max-bytes-len",
        "0",
    ]);
    assert_eq!(
        decode(sig, &output)[0],
        vec![
            DynSolValue::Bytes(vec![]),
            DynSolValue::String(String::new()),
            DynSolValue::Array(vec![])
        ]
    );
    let expected = format!("{}\n", Function::parse("ping()").unwrap().selector());
    assert_eq!(success(&["generate", "ping()"]), expected);
    assert_eq!(success(&["mutate", "ping()"]), expected);
    assert_eq!(
        success(&["mutate", "ping()", "--calldata", expected.trim()]),
        expected
    );
}

#[test]
fn mutation_accepts_cast_transfer_calldata_and_arguments() {
    // Canonical transfer(address,uint256), recipient 1 and amount 100.
    let calldata = concat!(
        "0xa9059cbb",
        "0000000000000000000000000000000000000000000000000000000000000001",
        "0000000000000000000000000000000000000000000000000000000000000064"
    );
    let sig = "transfer(address,uint256)";
    let args = [
        "mutate",
        sig,
        "0x0000000000000000000000000000000000000001",
        "100",
        "--seed",
        "42",
        "--count",
        "5",
    ];
    let output = success(&args);
    assert_eq!(output, success(&args));
    assert_eq!(
        output,
        success(&[
            "mutate",
            sig,
            "--calldata",
            calldata,
            "--seed",
            "42",
            "--count",
            "5"
        ])
    );
    assert_eq!(
        output,
        success(&[
            "mutate",
            "transfer(address,uint256)(bool)",
            "--calldata",
            calldata,
            "--seed",
            "42",
            "--count",
            "5"
        ])
    );
    assert_eq!(decode(sig, &output).len(), 5);
}

#[test]
fn each_mutation_starts_from_the_original_input() {
    let output = success(&["mutate", "f(bool)", "true", "--seed", "42", "--count", "3"]);
    assert_eq!(
        decode("f(bool)", &output),
        vec![vec![DynSolValue::Bool(false)]; 3]
    );
}

#[test]
fn mutation_accepts_negative_numbers_nested_values_and_strings() {
    let sig = "f(int256,(uint8,bool)[],string,bytes)";
    let output = success(&[
        "mutate",
        sig,
        "-1",
        "[(1,true),(2,false)]",
        "hello world",
        "0x1234",
        "--seed",
        "9",
        "--count",
        "4",
    ]);
    assert_eq!(decode(sig, &output).len(), 4);
    let output = success(&["mutate", "f(string)", "--seed", "2", "--", "--literal"]);
    assert_eq!(decode("f(string)", &output).len(), 1);
}

#[test]
fn rejects_invalid_arguments_without_stdout_or_panics() {
    for (args, message) in [
        (
            vec!["generate", "not a function"],
            "invalid function signature",
        ),
        (vec!["generate", "f(uint7)"], "invalid input type"),
        (
            vec!["generate", "f(uint256)", "--count", "0"],
            "invalid value",
        ),
        (vec!["mutate", "f(uint256)"], "expected 1 arguments, got 0"),
        (
            vec!["mutate", "f(uint256)", "1", "2"],
            "expected 1 arguments, got 2",
        ),
        (vec!["mutate", "f(uint8)", "256"], "invalid argument 1"),
        (vec!["mutate", "f(bool)", "perhaps"], "invalid argument 1"),
        (
            vec!["mutate", "f()", "--calldata", "0xzz"],
            "invalid calldata hex",
        ),
        (
            vec!["mutate", "f()", "--calldata", "0x1234"],
            "calldata must start with selector",
        ),
        (
            vec!["mutate", "f(uint256)", "1", "--calldata", "0x12345678"],
            "cannot be used with",
        ),
    ] {
        let output = cli(&args);
        assert!(!output.status.success(), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains(message), "{args:?}: {stderr}");
        assert!(!stderr.contains("panicked"), "{stderr}");
    }
}

#[test]
fn rejects_mismatched_truncated_and_noncanonical_calldata() {
    let sig = "f(uint256)";
    let selector = Function::parse(sig).unwrap().selector().to_string();
    let ping = Function::parse("ping()").unwrap().selector().to_string();
    for calldata in [
        "0x00000000".to_owned(),
        selector.clone(),
        format!("{selector}{}00", "00".repeat(32)),
        format!("{ping}{}", "00".repeat(32)),
    ] {
        let output = cli(&["mutate", sig, "--calldata", &calldata]);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(
            !String::from_utf8(output.stderr)
                .unwrap()
                .contains("panicked")
        );
    }
}
