#![forbid(unsafe_code)]

use std::path::PathBuf;

use cuaphp::bytecode::{
    ConstId, Constant, FunctionChunk, Instruction, Program, Reg, VerifyError, verify_program,
};
use cuaphp::cli::run_cli_with_host;
use cuaphp::host::{BufferHost, DiagnosticKind};
use cuaphp::vm::{ExecutionBudget, Vm};
use cuaphp::{execute_source, source_from_bytes};

fn single_fn_program(
    constants: Vec<Constant>,
    instructions: Vec<Instruction>,
    line_map: Vec<u32>,
    register_count: u32,
) -> Program {
    Program {
        halt_offset: None,
        deprecations: Vec::new(),
        hoisted_classes: Vec::new(),
        hoisted_functions: Vec::new(),
        source_path: None,
        constants,
        functions: vec![FunctionChunk {
            fn_names: Vec::new(),
            keeps_extra_args: false,
            name: b"__main".to_vec(),
            params: vec![],
            captures: vec![],
            return_type: None,
            strict_types: false,
            is_generator: false,
            this_slot: None,
            var_slots: vec![],
            superglobal_slots: vec![],
            argv_slot: None,
            argc_slot: None,
            instructions,
            line_map,
            register_count,
            call_specs: vec![],
            capture_bindings: vec![],
            exception_regions: vec![],
            static_count: 0,
            line: 0,
        }],
        classes: vec![],
    }
}

#[test]
fn vm_executes_hand_assembled_register_bytecode_without_parser() {
    // Computes 2 + 3 * 4 = 14 and echoes "14\n" directly on the VM.
    let program = single_fn_program(
        vec![
            Constant::Int(2),
            Constant::Int(3),
            Constant::Int(4),
            Constant::Bytes(b"\n".to_vec()),
        ],
        vec![
            Instruction::LoadConst {
                dst: Reg(0),
                constant: ConstId(0),
            },
            Instruction::LoadConst {
                dst: Reg(1),
                constant: ConstId(1),
            },
            Instruction::LoadConst {
                dst: Reg(2),
                constant: ConstId(2),
            },
            Instruction::Mul {
                dst: Reg(3),
                lhs: Reg(1),
                rhs: Reg(2),
            },
            Instruction::Add {
                dst: Reg(4),
                lhs: Reg(0),
                rhs: Reg(3),
            },
            Instruction::Echo { src: Reg(4) },
            Instruction::LoadConst {
                dst: Reg(5),
                constant: ConstId(3),
            },
            Instruction::Echo { src: Reg(5) },
            Instruction::Halt,
        ],
        vec![1, 1, 1, 1, 1, 2, 2, 2, 2],
        6,
    );

    let mut host = BufferHost::default();
    let mut vm = Vm::new(ExecutionBudget::default());
    let outcome = vm
        .execute(&program, &mut host)
        .expect("VM execution succeeded");

    assert_eq!(outcome.exit_code, 0);
    assert_eq!(host.stdout, vec![0x31, 0x34, 0x0a]);
    assert!(host.stderr.is_empty());
}

#[test]
fn bytecode_verifier_rejects_out_of_bounds_register_and_constant() {
    let bad_reg = single_fn_program(
        vec![Constant::Int(1)],
        vec![
            Instruction::LoadConst {
                dst: Reg(2),
                constant: ConstId(0),
            },
            Instruction::Halt,
        ],
        vec![1, 1],
        1,
    );
    assert_eq!(
        verify_program(&bad_reg),
        Err(VerifyError::RegisterOutOfBounds {
            func: 0,
            pc: 0,
            reg: 2,
            register_count: 1,
        })
    );

    let bad_const = single_fn_program(
        vec![],
        vec![
            Instruction::LoadConst {
                dst: Reg(0),
                constant: ConstId(0),
            },
            Instruction::Halt,
        ],
        vec![1, 1],
        1,
    );
    assert_eq!(
        verify_program(&bad_const),
        Err(VerifyError::ConstantOutOfBounds {
            func: 0,
            pc: 0,
            constant: 0,
            pool_len: 0,
        })
    );
}

#[test]
fn vm_enforces_step_budget() {
    let source = source_from_bytes("budget.php", b"<?php\n$a = 1 + 2 + 3;\necho $a;\n".to_vec());
    let mut host = BufferHost::default();
    let err = execute_source(
        &source,
        &mut host,
        ExecutionBudget {
            max_steps: 2,
            ..ExecutionBudget::default()
        },
    )
    .expect_err("must stop when budget is exceeded");
    assert_eq!(err.kind, DiagnosticKind::LimitExceeded);
}

#[test]
fn stage1_canonical_cases_match_exact_bytes() {
    // 1_01_hello
    let mut host = BufferHost::default();
    let s1 = source_from_bytes("1_01.php", b"<?php\necho \"Hello, PHP\\n\";\n".to_vec());
    execute_source(&s1, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(host.stdout, b"Hello, PHP\n");
    assert!(host.stderr.is_empty());

    // 1_02_bytes: NUL and 0xFF
    let mut host = BufferHost::default();
    let s2 = source_from_bytes("1_02.php", b"<?php\necho \"A\\x00B\\xFF\";\n".to_vec());
    execute_source(&s2, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(host.stdout, vec![0x41, 0x00, 0x42, 0xff]);
    assert!(host.stderr.is_empty());

    // 1_03_precedence: 2 + 3 * 4 = 14 -> 31 34 0a
    let mut host = BufferHost::default();
    let s3 = source_from_bytes(
        "1_03.php",
        b"<?php\n$a = 2 + 3 * 4;\necho $a, \"\\n\";\n".to_vec(),
    );
    execute_source(&s3, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(host.stdout, vec![0x31, 0x34, 0x0a]);
    assert!(host.stderr.is_empty());
}

#[test]
fn unseen_arithmetic_parentheses_and_chained_assignment_variants() {
    let code = br#"<?php
// Verify general precedence, parentheses, unary minus, chained assignment, and PHP 8 concat precedence
$x = (2 + 3) * 4;
$y = $z = 10 - 2 * 3 + -1;
echo $x, "|", $y, "|", $z, "|", "sum=" . 2 + 3, "\n";
"#;
    let source = source_from_bytes("variants.php", code.to_vec());
    let mut host = BufferHost::default();
    execute_source(&source, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(host.stdout, b"20|3|3|sum=5\n");
    assert!(host.stderr.is_empty());
}

#[test]
fn raw_non_utf8_source_bytes_preserved_verbatim() {
    // Literal 0xFF and 0x00 bytes directly inside PHP source code must NOT become U+FFFD.
    let mut code = Vec::new();
    code.extend_from_slice(b"<?php\necho \"raw:");
    code.push(0xff);
    code.push(0x00);
    code.extend_from_slice(b"end\\n\", 'lit\\'\\\\\\n';\n");

    let source = source_from_bytes("raw_bytes.php", code);
    let mut host = BufferHost::default();
    execute_source(&source, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(host.stdout, b"raw:\xff\x00end\nlit'\\\\n");
    assert!(host.stderr.is_empty());
}

#[test]
fn inline_text_outside_php_tags_and_close_tag_newline_strip() {
    let code = b"HEAD\n<?php echo 6 * 7 ?>\nTAIL";
    let source = source_from_bytes("inline.php", code.to_vec());
    let mut host = BufferHost::default();
    execute_source(&source, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(host.stdout, b"HEAD\n42TAIL");
}

#[test]
fn syntax_error_prevents_earlier_echo_from_executing() {
    let code = b"<?php\necho \"never\\n\";\n$x = ;\n";
    let source = source_from_bytes(PathBuf::from("/tmp/bad.php"), code.to_vec());
    let mut host = BufferHost::default();
    let err = execute_source(&source, &mut host, ExecutionBudget::default())
        .expect_err("syntax error must fail compilation");

    assert_eq!(err.kind, DiagnosticKind::ParseError);
    assert!(
        host.stdout.is_empty(),
        "must not emit stdout on parse error"
    );
    assert_eq!(
        err.format_cli(),
        b"Parse error: syntax error, unexpected token \";\" in /tmp/bad.php on line 3\n"
    );
}

#[test]
fn cli_runs_case_file_and_reports_syntax_error_with_exit_255() {
    let mut host = BufferHost::default();
    let exit_ok = run_cli_with_host(["tools/compat/cases/1_03_precedence.php"], &mut host);
    assert_eq!(exit_ok, 0);
    assert_eq!(host.stdout, vec![0x31, 0x34, 0x0a]);
    assert!(host.stderr.is_empty());

    let mut err_host = BufferHost::default();
    let exit_err = run_cli_with_host(["tools/compat/cases/2_08_syntax_error.php"], &mut err_host);
    assert_eq!(exit_err, 255);
    assert!(err_host.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&err_host.stderr);
    assert!(stderr.contains("Parse error: syntax error, unexpected token \";\""));
    assert!(stderr.contains("on line 3"));
}
