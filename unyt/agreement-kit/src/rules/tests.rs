use super::*;

#[test]
fn comments_and_strings_are_blanked_without_moving_anything() {
    let source = "let a = 1; // 2.5\nlet b = \"to_num\"; /* x /* y */ z */ let c = 'q';";
    let bare = blank(source, true);
    assert_eq!(bare.len(), source.len());
    assert!(!bare.contains("to_num") && !bare.contains("2.5") && !bare.contains('z'));
    let kept = blank(source, false);
    assert!(kept.contains("\"to_num\"") && !kept.contains("2.5"));
}

#[test]
fn float_literals_are_found_and_integers_and_strings_are_not() {
    for yes in ["let x = 0.5;", "let x = 1e3;", "a + 12.50", "x * 2E-3"] {
        assert!(has_float_literal(yes), "{yes}");
    }
    for no in [
        "let x = 5;",
        "a.b1.5",
        "let s = 1_000;",
        "foo2.5x",
        "v[0].x",
    ] {
        assert!(!has_float_literal(&blank(no, true)), "{no}");
    }
    assert!(!has_float_literal(&blank("let s = \"0.5\";", true)));
}

#[test]
fn input_reads_are_found_by_map() {
    let code = "for a in consumed_inputs.spender_allocations { inputs.receiver.data; \
                x.inputs.other; consumed_inputs . padded }";
    let found = reads(&blank(code, true));
    assert_eq!(
        found,
        [
            ("consumed_inputs", "spender_allocations".to_owned()),
            ("inputs", "receiver".to_owned()),
            ("consumed_inputs", "padded".to_owned()),
        ]
    );
}
