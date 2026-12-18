use super::*;
use sha2::{Digest, Sha256};

#[test]
fn schema_identity_covers_both_directions() -> Result<(), serde_json::Error> {
    for (contract, contents, request, response) in [
        (
            VERIFIER,
            include_str!("../verifier.json"),
            "Input",
            "Verdict",
        ),
        (
            PLANNER,
            include_str!("../planner.json"),
            "Plan",
            "Directive",
        ),
        (
            SHOULD_STOP,
            include_str!("../should_stop.json"),
            "Input",
            "Stop",
        ),
    ] {
        let actual: [u8; 32] = Sha256::digest(contents).into();
        assert_eq!(contract.schema_sha256, actual);
        let schema: serde_json::Value = serde_json::from_str(contents)?;
        assert_eq!(schema["namespace"], NAMESPACE);
        assert_eq!(schema["operation"], contract.operation);
        assert_eq!(schema["major"], MAJOR);
        assert_eq!(schema["revision"], REVISION);
        assert!(schema.get("max_bytes_per_message").is_none());
        assert_eq!(schema["request"], request);
        assert_eq!(schema["response"], response);
    }
    Ok(())
}

fn verdict() -> Verdict {
    Verdict {
        score: 100,
        satisfied: true,
        evidence_quality: "verified".into(),
        critical_gaps: vec!["a".into(), "".into()],
        iteration_summary: "b".into(),
        reason: "c".into(),
    }
}

const VERDICT: &[u8] = b"\x64\x01\x03\x02\0\x01\0a\0\0\x01\0b\x01\0c";

fn check_frame<T: std::fmt::Debug + Eq>(
    wire: &[u8],
    decode: fn(&[u8]) -> Result<T, Error>,
    expected: T,
) {
    assert_eq!(decode(wire), Ok(expected));
    for end in 0..wire.len() {
        assert_eq!(decode(&wire[..end]), Err(Error::Invalid));
    }
    assert_eq!(decode(&[wire, &[0]].concat()), Err(Error::Invalid));
}

#[test]
fn exact_verifier_vectors_and_strict_framing() -> Result<(), Error> {
    let request = Input {
        target: "go".into(),
        transcript: "猫\0".into(),
    };
    let bytes = b"\x02\0go\x04\0\xe7\x8c\xab\0";
    assert_eq!(request.encode()?, bytes);
    check_frame(bytes, Input::decode, request);
    check_frame(bytes, Input::validate, ());
    assert_eq!(verdict().encode()?, VERDICT);
    check_frame(VERDICT, Verdict::decode, verdict());
    check_frame(VERDICT, Verdict::validate, ());
    Ok(())
}

#[test]
fn planner_vectors_cover_nested_fields_and_empty_strings() -> Result<(), Error> {
    let request = Plan {
        target: "g".into(),
        history: vec!["h".into(), "".into()],
        last: verdict(),
        planner_notes: "n".into(),
    };
    let bytes = [b"\x01\0g\x02\0\x01\0h\0\0".as_slice(), VERDICT, b"\x01\0n"].concat();
    assert_eq!(request.encode()?, bytes);
    let borrowed = VerdictRef::from(&request.last);
    assert_eq!(
        Plan::encode_parts("g", &request.history, borrowed, "n")?,
        bytes
    );
    check_frame(&bytes, Plan::decode, request);
    let reply = Directive {
        directive: "x".into(),
        continuity_brief: "".into(),
        planner_notes: "n".into(),
        strategy_change: true,
        change_note: "z".into(),
    };
    let bytes = b"\x01\0x\0\0\x01\0n\x01\x01\0z";
    assert_eq!(reply.encode()?, bytes);
    check_frame(bytes, Directive::decode, reply);
    Ok(())
}

#[test]
fn stop_vectors_and_invalid_flags() -> Result<(), Error> {
    let reply = Stop {
        stop: false,
        reason: "no".into(),
    };
    let bytes = b"\0\x02\0no";
    assert_eq!(reply.encode()?, bytes);
    check_frame(bytes, Stop::decode, reply);
    assert_eq!(Stop::decode(b"\x02\0\0"), Err(Error::Invalid));
    assert_eq!(
        Directive::decode(b"\0\0\0\0\0\0\x02\0\0"),
        Err(Error::Invalid)
    );
    Ok(())
}

#[test]
fn rejects_invalid_utf8_lengths_counts_and_domain_values() {
    for bytes in [
        b"\xff\xff".as_slice(),
        b"\x01\0\xff\0\0",
        b"\x01\0\xc3\x01\0\xa9",
    ] {
        assert_eq!(Input::validate(bytes), Err(Error::Invalid));
        assert_eq!(Input::decode(bytes), Err(Error::Invalid));
    }
    assert_eq!(Plan::decode(b"\0\0\xff\xff"), Err(Error::Invalid));
    for (index, value) in [
        (0, 101),
        (1, 2),
        (2, 4),
        (4, 255),
        (6, 255),
        (7, 255),
        (12, 255),
        (15, 255),
    ] {
        let mut bad = VERDICT.to_vec();
        bad[index] = value;
        assert_eq!(Verdict::validate(&bad), Err(Error::Invalid));
        assert_eq!(Verdict::decode(&bad), Err(Error::Invalid));
    }
    assert_eq!(
        Verdict {
            score: 101,
            ..verdict()
        }
        .encode(),
        Err(Error::Invalid)
    );
    assert_eq!(
        Verdict {
            evidence_quality: "unknown".into(),
            ..verdict()
        }
        .encode(),
        Err(Error::Invalid)
    );
}

#[test]
fn each_field_retains_its_wire_width_without_a_message_cutoff() -> Result<(), Error> {
    let full = "初".repeat(usize::from(u16::MAX) / 3);
    let bytes = Input::encode_parts(&full, &full)?;
    assert_eq!(bytes.len(), 4 + 2 * full.len());
    Input::validate(&bytes)?;
    let request = Input::decode(&bytes)?;
    assert_eq!(request.target, full);
    assert_eq!(request.transcript, full);
    let mut last = verdict();
    last.reason.clone_from(&full);
    let bytes = last.encode()?;
    Verdict::validate(&bytes)?;
    assert_eq!(Verdict::decode(&bytes)?, last);
    let history = vec![full.clone(), full.clone()];
    let plan = Plan::decode(&Plan::encode_parts("goal", &history, &last, &full)?)?;
    assert_eq!(plan.last, last);
    assert_eq!(plan.history, history);
    assert_eq!(plan.planner_notes, full);
    Ok(())
}

#[test]
fn reject_unrepresentable_field_lengths_and_counts_instead_of_wrapping() {
    let too_many = usize::from(u16::MAX) + 1;
    let text = "x".repeat(too_many);
    assert_eq!(Input::encode_parts("", &text), Err(Error::TooLarge));
    assert_eq!(Input::encode_parts(&text, ""), Err(Error::TooLarge));
    let stop = Stop {
        stop: false,
        reason: text,
    };
    assert_eq!(stop.encode(), Err(Error::TooLarge));
    assert_eq!(
        Plan::encode_parts("", &vec![String::new(); too_many], &verdict(), ""),
        Err(Error::TooLarge)
    );
}
