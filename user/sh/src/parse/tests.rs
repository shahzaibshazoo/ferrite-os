use super::*;

#[test]
fn parses_core_shell_constructs() {
    let src = r#"
x=1
echo "hello $x" | cat
if [[ -n $x ]]; then
    for i in a b; do
        echo $((i + 1))
    done
fi
"#;
    let prog = parse(src).unwrap();
    assert_eq!(prog.items.len(), 3);
}

#[test]
fn detects_incomplete_commands() {
    let aliases = BTreeMap::new();
    assert!(is_incomplete("if true; then", &aliases));
    assert!(is_incomplete("echo 'unterminated", &aliases));
    assert!(!is_incomplete("echo ok\n", &aliases));
}

#[test]
fn parses_heredoc_and_functions() {
    let src = "f() {\n cat <<EOF\nhello $USER\nEOF\n}\n";
    let prog = parse(src).unwrap();
    assert_eq!(prog.items.len(), 1);
}
