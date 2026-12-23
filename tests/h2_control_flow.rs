#![forbid(unsafe_code)]

use std::path::PathBuf;

use cuaphp::bytecode::{FunctionChunk, Instruction, Program, VerifyError, verify_program};
use cuaphp::host::{BufferHost, DiagnosticKind};
use cuaphp::vm::ExecutionBudget;
use cuaphp::{execute_source, source_from_bytes};

#[test]
fn short_circuit_logical_operators_skip_rhs_side_effects() {
    let code = b"<?php\n$n = 0;\nfalse && ++$n;\ntrue || ++$n;\ntrue && ++$n;\nfalse || ++$n;\necho $n, \"\\n\";\n";
    let src = source_from_bytes("sc.php", code.to_vec());
    let mut host = BufferHost::default();
    let out = execute_source(&src, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(out.exit_code, 0);
    assert_eq!(host.stdout, b"2\n");
    assert!(host.stderr.is_empty());
}

#[test]
fn php85_coercion_and_var_dump_parity() {
    let code = b"<?php\nvar_dump(0 == \"text\", \"08\" == 8, \"08\" === 8, \"08\" == \"8\", \"5\" + 2, null == \"\", 10 / 2, 5 / 2);\n";
    let src = source_from_bytes("coercion.php", code.to_vec());
    let mut host = BufferHost::default();
    execute_source(&src, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(
        String::from_utf8(host.stdout).unwrap(),
        "bool(false)\nbool(true)\nbool(false)\nbool(true)\nint(7)\nbool(true)\nint(5)\nfloat(2.5)\n"
    );
}

#[test]
fn undefined_variable_emits_warning_and_at_suppresses_it() {
    let code = b"<?php\necho \"a\\n\";\necho $missing;\necho @$missing2;\necho \"b\\n\";\n";
    let src = source_from_bytes(PathBuf::from("/tmp/warn.php"), code.to_vec());
    let mut host = BufferHost::default();
    let out = execute_source(&src, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(out.exit_code, 0);
    assert_eq!(host.stdout, b"a\nb\n");
    assert_eq!(
        host.stderr,
        b"Warning: Undefined variable $missing in /tmp/warn.php on line 3\n"
    );
}

#[test]
fn exit_returns_status_code_and_halts_subsequent_output() {
    let code = b"<?php\necho \"done\\n\";\nexit(7);\necho \"unreachable\\n\";\n";
    let src = source_from_bytes("exit.php", code.to_vec());
    let mut host = BufferHost::default();
    let out = execute_source(&src, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(out.exit_code, 7);
    assert_eq!(host.stdout, b"done\n");
    assert!(host.stderr.is_empty());

    let msg_code = b"<?php\nexit(\"bye\\n\");\necho \"never\";\n";
    let msg_src = source_from_bytes("exit_msg.php", msg_code.to_vec());
    let mut msg_host = BufferHost::default();
    let msg_out = execute_source(&msg_src, &mut msg_host, ExecutionBudget::default()).unwrap();
    assert_eq!(msg_out.exit_code, 0);
    assert_eq!(msg_host.stdout, b"bye\n");
}

#[test]
fn loops_switch_break_and_continue_behave_accurately() {
    let code = br#"<?php
$sum = 0;
for ($i = 1; $i <= 6; $i++) {
    if ($i === 3) continue;
    if ($i === 6) break;
    $sum += $i;
}
$w = 0;
$k = 3;
while ($k > 0) {
    $w += $k;
    $k--;
}
$d = 0;
do {
    $d++;
} while ($d < 2);
$sw = "";
switch ("1") {
    case 0: $sw .= "bad"; break;
    case 1: $sw .= "one";
    case 2: $sw .= "+two"; break;
    default: $sw .= "def";
}
echo $sum, "|", $w, "|", $d, "|", $sw, "\n";
"#;
    let src = source_from_bytes("loops.php", code.to_vec());
    let mut host = BufferHost::default();
    execute_source(&src, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(host.stdout, b"12|6|2|one+two\n");
}

#[test]
fn division_by_zero_produces_runtime_error() {
    let src = source_from_bytes("div0.php", b"<?php\necho 1 / 0;\n".to_vec());
    let mut host = BufferHost::default();
    let err = execute_source(&src, &mut host, ExecutionBudget::default()).unwrap_err();
    assert_eq!(err.kind, DiagnosticKind::RuntimeError);
    assert!(err.message.contains("Division by zero"));
}

#[test]
fn verifier_rejects_out_of_bounds_jump_target() {
    let bad = Program {
        halt_offset: None,
        deprecations: Vec::new(),
        hoisted_classes: Vec::new(),
        hoisted_functions: Vec::new(),
        source_path: None,
        constants: vec![],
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
            instructions: vec![Instruction::Jump { target: 99 }, Instruction::Halt],
            line_map: vec![1, 1],
            register_count: 0,
            call_specs: vec![],
            capture_bindings: vec![],
            exception_regions: vec![],
            static_count: 0,
            line: 0,
        }],
        classes: vec![],
    };
    assert_eq!(
        verify_program(&bad),
        Err(VerifyError::JumpTargetOutOfBounds {
            func: 0,
            pc: 0,
            target: 99,
            len: 2,
        })
    );
}

#[test]
fn direct_variable_operands_preserve_php_evaluation_order_and_warnings() {
    let code = br#"<?php
$i = 1; echo $i + $i++, ",";
$i = 1; echo $i + ++$i, ",";
$i = 2; echo $i * ($i = 5), ",";
$i = 2; echo $i - ($i += 3), ",";
$a = [1]; echo $a[0] + ($a[0] = 9), ",";
$i = 1; $i += $i++; echo $i, ",";
$i = 1; $i += ++$i; echo $i, ",";
$s = "a"; echo $s . ($s = "b"), ",";
$s = "a"; $s .= ($s = "b"); echo $s, ",";
unset($u); echo $u + ($u = 5), ",";
unset($v1, $v2); echo $v1 + $v2, ",";
unset($x); echo ($x ? "T" : "F"), ",";
function ret_undef() { return $nope; }
echo (ret_undef() === null ? "N" : "X"), ",";
class Guard { public function __destruct() { echo "D"; } }
if (new Guard()) { echo "B"; }
echo "\n";
"#;
    let src = source_from_bytes("eval_order.php", code.to_vec());
    let mut host = BufferHost::default();
    execute_source(&src, &mut host, ExecutionBudget::default()).unwrap();
    assert_eq!(host.stdout, b"3,4,25,0,10,3,4,bb,bb,10,0,F,N,DB\n");
    let stderr = String::from_utf8_lossy(&host.stderr);
    assert!(stderr.contains("Undefined variable $v1"), "{stderr}");
    assert!(stderr.contains("Undefined variable $v2"), "{stderr}");
    assert!(stderr.contains("Undefined variable $x"), "{stderr}");
    assert!(stderr.contains("Undefined variable $nope"), "{stderr}");
    assert!(
        !stderr.contains("Undefined variable $u"),
        "$u is assigned before + reads it: {stderr}"
    );

    // Throwing error handler fires before return-type check on `return $undef`.
    let ret_err_code = br#"<?php
set_error_handler(function($s, $m) { throw new RuntimeException($m); });
function need_str(): string { return $missing; }
try {
    need_str();
} catch (RuntimeException $e) {
    echo "caught:", $e->getMessage(), "\n";
}
// Path-key temps are consumed so WeakMap self-cycles collect cleanly.
$map = new WeakMap();
$map[$map] = $map;
$ref = WeakReference::create($map);
$map = null;
gc_collect_cycles();
echo ($ref->get() === null ? "gc_ok" : "gc_leaked"), "\n";
"#;
    let ret_src = source_from_bytes("ret_err_and_wm.php", ret_err_code.to_vec());
    let mut ret_host = BufferHost::default();
    execute_source(&ret_src, &mut ret_host, ExecutionBudget::default()).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&ret_host.stdout),
        "caught:Undefined variable $missing\ngc_ok\n"
    );
}
