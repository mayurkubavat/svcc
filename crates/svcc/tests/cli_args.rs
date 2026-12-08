//! Integration tests for `svcc` CLI leading-flag & filelist handling (`rtl2sc`, `rtl-prove`, `rtl-cosim`).

use std::path::PathBuf;
use std::process::Command;

fn svcc_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_svcc"))
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("svcc-cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn cli_rtl2sc_and_rtl_prove_accept_leading_flags_and_filelists() {
    let tmp = TempDir::new("leading-flags");
    let rtl_dir = tmp.0.join("rtl");
    let inc_dir = tmp.0.join("inc");
    std::fs::create_dir_all(&rtl_dir).unwrap();
    std::fs::create_dir_all(&inc_dir).unwrap();

    std::fs::write(inc_dir.join("defs.svh"), "`define ADD_VAL 8'd3\n").unwrap();
    std::fs::write(
        rtl_dir.join("leaf.sv"),
        "`include \"defs.svh\"\nmodule leaf #(parameter int K = 1) (input logic [7:0] a, output logic [7:0] y);\n  `ifdef USE_SUB\n  assign y = a - K[7:0];\n  `else\n  assign y = a + `ADD_VAL + K[7:0];\n  `endif\nendmodule\n",
    )
    .unwrap();
    std::fs::write(
        rtl_dir.join("top.sv"),
        "module top #(parameter int P = 2) (input logic [7:0] a, output logic [7:0] y);\n  leaf #(.K(P)) u (.a(a), .y(y));\nendmodule\n",
    )
    .unwrap();
    let fl_path = tmp.0.join("design.f");
    std::fs::write(
        &fl_path,
        format!(
            "+incdir+{}\n-C {}\nleaf.sv\ntop.sv\n",
            inc_dir.display(),
            rtl_dir.display()
        ),
    )
    .unwrap();

    // 1. Leading `-f <filelist>` with `rtl2sc`
    let out_hpp = tmp.0.join("out_fl.hpp");
    let r = Command::new(svcc_bin())
        .args(["rtl2sc", "-f"])
        .arg(&fl_path)
        .args(["-G", "P=4", "--top", "top", "-o"])
        .arg(&out_hpp)
        .output()
        .expect("run svcc rtl2sc -f");
    assert!(
        r.status.success(),
        "rtl2sc -f failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&r.stdout),
        String::from_utf8_lossy(&r.stderr)
    );
    let emitted = std::fs::read_to_string(&out_hpp).expect("read out_fl.hpp");
    assert!(emitted.contains("SC_MODULE(top)"), "{emitted}");
    assert!(emitted.contains("SC_MODULE(leaf)"), "{emitted}");

    // 2. Leading `-f <filelist>` with `rtl-prove --json`
    let p = Command::new(svcc_bin())
        .args(["rtl-prove", "-f"])
        .arg(&fl_path)
        .args(["-G", "P=4", "--top", "top", "--json"])
        .output()
        .expect("run svcc rtl-prove -f");
    assert!(
        p.status.success(),
        "rtl-prove -f failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&p.stdout),
        String::from_utf8_lossy(&p.stderr)
    );
    let json_out = String::from_utf8_lossy(&p.stdout);
    assert!(json_out.contains("ProvedInductive"), "{json_out}");

    // 3. Leading `+define+...` and `-C <dir>` with `rtl2sc` and `rtl-prove`
    let inc_flag = format!("+incdir+{}", inc_dir.display());
    let r_def = Command::new(svcc_bin())
        .args(["rtl2sc", "+define+USE_SUB", &inc_flag, "-C"])
        .arg(&rtl_dir)
        .args(["leaf.sv", "--top", "leaf"])
        .output()
        .expect("run svcc rtl2sc +define+ -C");
    assert!(
        r_def.status.success(),
        "rtl2sc +define+ -C failed: {}",
        String::from_utf8_lossy(&r_def.stderr)
    );
    let sc_sub = String::from_utf8_lossy(&r_def.stdout);
    assert!(sc_sub.contains("a.read() - 1U"), "{sc_sub}");

    let p_def = Command::new(svcc_bin())
        .args(["rtl-prove", "+define+USE_SUB", &inc_flag, "-C"])
        .arg(&rtl_dir)
        .args(["leaf.sv", "--top", "leaf"])
        .output()
        .expect("run svcc rtl-prove +define+ -C");
    assert!(
        p_def.status.success(),
        "rtl-prove +define+ -C failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&p_def.stdout),
        String::from_utf8_lossy(&p_def.stderr)
    );

    // 4. Leading `+define+` with `rtl2sc --upf`
    let upf_path = tmp.0.join("leaf.upf");
    std::fs::write(&upf_path, "create_power_domain PD_TOP -include_scope\n").unwrap();
    let r_upf = Command::new(svcc_bin())
        .args(["rtl2sc", "+define+USE_SUB", &inc_flag, "-C"])
        .arg(&rtl_dir)
        .args(["leaf.sv", "--top", "leaf", "--upf"])
        .arg(&upf_path)
        .output()
        .expect("run svcc rtl2sc +define+ --upf");
    assert!(
        r_upf.status.success(),
        "rtl2sc +define+ --upf failed: {}",
        String::from_utf8_lossy(&r_upf.stderr)
    );
    let sc_upf = String::from_utf8_lossy(&r_upf.stdout);
    assert!(sc_upf.contains("SC_MODULE(leaf)"), "{sc_upf}");
}

#[test]
fn cli_rtl_cosim_accepts_leading_flags() {
    let tmp = TempDir::new("cosim-leading-flags");
    let rtl_dir = tmp.0.join("rtl");
    std::fs::create_dir_all(&rtl_dir).unwrap();
    std::fs::write(
        rtl_dir.join("dut.sv"),
        "module dut #(parameter int K = 1) (input logic [7:0] a, output logic [7:0] y);\n  `ifdef INV\n  assign y = ~a + K[7:0];\n  `else\n  assign y = a + K[7:0];\n  `endif\nendmodule\n",
    )
    .unwrap();
    let fl_path = tmp.0.join("cosim.f");
    std::fs::write(
        &fl_path,
        format!("-C {}\n+define+INV\ndut.sv\n", rtl_dir.display()),
    )
    .unwrap();

    // Even without Verilator, an invalid input via `-f` must fail on SV/SystemC, never on `-f` as a path.
    let bad_fl = tmp.0.join("missing.f");
    std::fs::write(&bad_fl, "no_such_file.sv\n").unwrap();
    let bad = Command::new(svcc_bin())
        .args(["rtl-cosim", "-f"])
        .arg(&bad_fl)
        .output()
        .expect("run svcc rtl-cosim -f missing.f");
    assert!(!bad.status.success());
    let bad_err = String::from_utf8_lossy(&bad.stderr);
    assert!(
        !bad_err.contains("cannot read -f"),
        "rtl-cosim treated -f as source path: {bad_err}"
    );

    if Command::new("verilator").arg("--version").output().is_ok() {
        let cosim = Command::new(svcc_bin())
            .args(["rtl-cosim", "-f"])
            .arg(&fl_path)
            .args(["-G", "K=3", "--top", "dut", "--steps", "200"])
            .output()
            .expect("run svcc rtl-cosim -f");
        assert!(
            cosim.status.success(),
            "rtl-cosim -f failed: stdout={}\nstderr={}",
            String::from_utf8_lossy(&cosim.stdout),
            String::from_utf8_lossy(&cosim.stderr)
        );
        let out = String::from_utf8_lossy(&cosim.stdout);
        assert!(out.contains("[PASS] cosim 'dut'"), "{out}");
    }
}
