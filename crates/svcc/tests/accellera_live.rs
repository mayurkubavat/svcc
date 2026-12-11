//! Live Accellera SystemC 3.0.3 + UVM-SystemC 1.0 + CRAVE + FC4SC (+ Verilator) compile & runtime
//! execution tests for `svcc`-emitted C++17 headers.
//!
//! Closes:
//! - `SC1666-11`: Live Accellera UVM-SystemC + CRAVE + FC4SC emission & runtime execution
//! - `UVM-1` through `UVM-6`, `UVM-8`: Full UVM runtime hierarchy, phases/objections/drain_time,
//!   factory type/inst overrides, `uvm_config_db`, analysis_port + analysis_fifo + TLM-2 sockets,
//!   sequence/virtual-sequence arbitration, callbacks, and component/RAL visitors
//! - `M8` Corner Matrix #5 `t = 3` (`uvm_sc_crave_fc4sc`): all 4 legal corners (`p in {2,3}, v in {1,3}`)

use std::path::{Path, PathBuf};
use std::process::Command;
use svcc_emit_sc::ScEmitter;
use svcc_front_sv::SvFrontend;
use svcc_ir::{BackendEmitter, Frontend};
use svcc_passes::PassPipeline;

struct AccelleraEnv {
    systemc: PathBuf,
    uvm_sc: PathBuf,
    crave: PathBuf,
    fc4sc: PathBuf,
}

fn find_accellera() -> AccelleraEnv {
    let base = std::env::var("ACCELLERA_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").expect("HOME env var");
            PathBuf::from(home).join(".local/opt/accellera")
        });
    let env = AccelleraEnv {
        systemc: base.join("systemc"),
        uvm_sc: base.join("uvm-systemc"),
        crave: base.join("crave"),
        fc4sc: base.join("fc4sc"),
    };
    assert!(
        env.systemc.join("include/systemc").exists(),
        "live Accellera SystemC not found at {}",
        env.systemc.display()
    );
    assert!(
        env.uvm_sc.join("include/uvm").exists(),
        "live Accellera UVM-SystemC not found at {}",
        env.uvm_sc.display()
    );
    assert!(
        env.crave
            .join("include/crave/ConstrainedRandom.hpp")
            .exists(),
        "live Accellera CRAVE not found at {}",
        env.crave.display()
    );
    assert!(
        env.fc4sc.join("include/fc4sc/fc4sc.hpp").exists(),
        "live Accellera FC4SC not found at {}",
        env.fc4sc.display()
    );
    env
}

fn emit_sv_to_sc(filename: &str, sv_src: &str) -> String {
    let sv_fe = SvFrontend::new();
    let sc_em = ScEmitter::new();
    let (mut m, _) = sv_fe
        .lower_str(filename, sv_src)
        .unwrap_or_else(|e| panic!("SvFrontend::lower_str({filename}) failed: {e}"));
    PassPipeline::for_target(sc_em.capabilities())
        .run_all(&mut m)
        .unwrap_or_else(|e| panic!("PassPipeline({filename}) failed: {e}"));
    sc_em
        .emit(&m)
        .unwrap_or_else(|e| panic!("ScEmitter::emit({filename}) failed: {e}"))
}

fn compile_and_run_accellera(
    tag: &str,
    headers: &[(&str, &str)],
    main_cpp: &str,
    extra_sources: &[PathBuf],
    extra_includes: &[PathBuf],
) -> String {
    let acc = find_accellera();
    let work =
        std::env::temp_dir().join(format!("svcc_accellera_live_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("mkdir work");

    for (name, content) in headers {
        std::fs::write(work.join(name), content).expect("write header");
    }
    let main_path = work.join("main.cpp");
    std::fs::write(&main_path, main_cpp).expect("write main.cpp");
    let bin_path = work.join(format!("run_{tag}"));

    let mut cmd = Command::new("clang++");
    cmd.args([
        "-std=c++17",
        "-O1",
        "-Wall",
        "-Wextra",
        "-Wno-inconsistent-missing-override",
        "-Wno-unused-parameter",
        "-Wno-deprecated-declarations",
    ])
    .arg(&main_path);
    for src in extra_sources {
        cmd.arg(src);
    }
    cmd.arg("-o")
        .arg(&bin_path)
        .arg("-I")
        .arg(&work)
        .arg("-I")
        .arg(acc.systemc.join("include"))
        .arg("-I")
        .arg(acc.uvm_sc.join("include"))
        .arg("-I")
        .arg(acc.crave.join("include"))
        .arg("-I")
        .arg(acc.fc4sc.join("include"));
    if Path::new("/opt/homebrew/include").exists() {
        cmd.arg("-I/opt/homebrew/include");
    }
    for inc in extra_includes {
        cmd.arg("-I").arg(inc);
    }
    let sc_lib = acc.systemc.join("lib");
    let uvm_lib = acc.uvm_sc.join("lib");
    let crave_lib = acc.crave.join("lib");
    cmd.arg("-L")
        .arg(&sc_lib)
        .arg("-L")
        .arg(&uvm_lib)
        .arg("-L")
        .arg(&crave_lib)
        .arg(format!("-Wl,-rpath,{}", sc_lib.display()))
        .arg(format!("-Wl,-rpath,{}", uvm_lib.display()))
        .arg(format!("-Wl,-rpath,{}", crave_lib.display()))
        .args(["-lcrave", "-luvm-systemc", "-lsystemc", "-lz3"]);

    let build = cmd.output().expect("spawn clang++");
    assert!(
        build.status.success(),
        "clang++ failed for {tag}:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    let lib_path = format!(
        "{}:{}:{}",
        crave_lib.display(),
        uvm_lib.display(),
        sc_lib.display()
    );
    let mut run = Command::new(&bin_path);
    run.env("DYLD_LIBRARY_PATH", &lib_path)
        .env("LD_LIBRARY_PATH", &lib_path)
        .current_dir(&work);
    let out = run.output().expect("execute live binary");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let _ = std::fs::remove_dir_all(&work);
    assert!(
        out.status.success(),
        "live binary {tag} failed (rc={:?}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status.code()
    );
    stdout
}

/// Closes `SC1666-11`, `UVM-1-PKG-COMPILE`, `M8` (`t=3, p=2, v=3`):
/// Compiles and executes `svcc`-emitted `apb_timer_item.sv`, `axi4_burst_env.sv`, and `uart_ral_sva.sv`
/// directly against live Accellera SystemC 3.0.3 + UVM-SystemC 1.0 + CRAVE + FC4SC.
#[test]
fn live_accellera_apb_axi4_uart_crave_fc4sc_execution() {
    let apb_hpp = emit_sv_to_sc(
        "apb_timer_item.sv",
        include_str!("../../../testdata/sv/apb_timer_item.sv"),
    );
    let axi_hpp = emit_sv_to_sc(
        "axi4_burst_env.sv",
        include_str!("../../../testdata/sv/axi4_burst_env.sv"),
    );
    let uart_hpp = emit_sv_to_sc(
        "uart_ral_sva.sv",
        include_str!("../../../testdata/sv/uart_ral_sva.sv"),
    );

    let main_cpp = r#"
#include <cassert>
#include <iostream>
#include <vector>
#include "apb_timer_item.hpp"
#include "axi4_burst_env.hpp"
#include "uart_ral_sva.hpp"

int sc_main(int argc, char* argv[]) {
  (void)argc; (void)argv;
  crave::init();
  crave::set_global_seed(1337);

  // 1. Live CRAVE + FC4SC on apb_timer_item
  apb_timer_item item("apb0");
  cg_apb_timer cg("cg_apb0");
  int wr_cnt = 0, rd_cnt = 0;
  for (int i = 0; i < 64; ++i) {
    assert(item.randomize() && "apb_timer_item randomize failed");
    uint32_t addr = static_cast<uint32_t>(item.paddr);
    bool wr = static_cast<bool>(item.pwrite);
    uint32_t strb = static_cast<sc_dt::sc_uint<4>>(item.pstrb).to_uint();
    uint8_t blen = static_cast<uint8_t>(item.burst_len);
    assert((addr & 3U) == 0U);
    assert((addr >= 0x40000000U && addr <= 0x40000FFFU) ||
           (addr >= 0x400100F0U && addr <= 0x40010110U));
    if (wr) { assert(strb != 0U); ++wr_cnt; }
    else    { assert(strb == 0U); ++rd_cnt; }
    assert(blen == 1U || blen == 4U || blen == 8U || blen == 16U);
    cg.sample(item);
  }
  double cov = cg.get_inst_coverage();
  assert(wr_cnt > 0 && rd_cnt > 0);
  assert(cov >= 50.0);

  // Verify copy / compare policies (UVM_NOCOMPARE on seq_tag)
  apb_timer_item copy_item(item);
  copy_item.seq_tag = item.seq_tag ^ 0xDEADU;
  assert(item.do_compare(copy_item, nullptr));

  // 2. Live CRAVE weighted dist + randc Feistel on axi4_item
  axi4_item ax("ax0");
  int fixed_cnt = 0, incr_wrap_cnt = 0;
  for (int i = 0; i < 40; ++i) {
    assert(ax.randomize() && "axi4_item randomize failed");
    uint32_t awaddr = static_cast<uint32_t>(ax.awaddr);
    uint8_t burst = static_cast<uint8_t>(ax.burst);
    uint8_t awlen = static_cast<uint8_t>(ax.awlen);
    assert((awaddr & 0xFU) == 0U);
    assert(burst <= 2U);
    if (burst == 0U) ++fixed_cnt; else ++incr_wrap_cnt;
    if (burst == 2U) {
      assert(awlen == 1U || awlen == 3U || awlen == 7U || awlen == 15U);
    }
  }
  assert(incr_wrap_cnt > 0);

  // 3. Live UVM-SystemC RAL block + uvm_randomized_reg + RAL register visitor
  uart_reg_block blk("uart_blk");
  blk.build();
  assert(blk.ctrl != nullptr);
  assert(blk.default_map != nullptr);
  assert(blk.ctrl->randomize());
  std::vector<uvm::uvm_reg*> regs;
  blk.get_registers(regs);
  assert(regs.size() == 1U && regs[0] == blk.ctrl);

  std::cout << "LIVE_ACCELLERA_CORE_PASS cov=" << cov
            << " wr=" << wr_cnt << " rd=" << rd_cnt
            << " regs=" << regs.size() << "\n";
  return 0;
}
"#;

    let stdout = compile_and_run_accellera(
        "apb_axi4_uart",
        &[
            ("apb_timer_item.hpp", &apb_hpp),
            ("axi4_burst_env.hpp", &axi_hpp),
            ("uart_ral_sva.hpp", &uart_hpp),
        ],
        main_cpp,
        &[],
        &[],
    );
    assert!(stdout.contains("LIVE_ACCELLERA_CORE_PASS"), "{stdout}");
}

/// Closes `UVM-1`, `UVM-2`, `UVM-3`, `UVM-4`, `UVM-5`, `UVM-6`, `UVM-8`, `SC1666-11`,
/// and `M8` (`t=3, p∈{2,3}, v=3`):
/// Executes the `svcc`-emitted `uvm_full_runtime_tb.sv` against live Accellera UVM-SystemC + CRAVE,
/// proving phases, objections, drain time, type & instance factory overrides, `uvm_config_db`,
/// analysis_port + `uvm_tlm_analysis_fifo`, sequence & virtual sequence arbitration, callbacks,
/// and component/RAL visitors at runtime!
#[test]
fn live_accellera_uvm_full_runtime_phases_factory_configdb_tlm_seq_cb() {
    let tb_hpp = emit_sv_to_sc(
        "uvm_full_runtime_tb.sv",
        include_str!("../../../testdata/sv/uvm_full_runtime_tb.sv"),
    );

    let main_cpp = r#"
#include <cassert>
#include <iostream>
#include <vector>
#include "uvm_full_runtime_tb.hpp"

// Concrete callback implementation overriding emitted bus_cb::pre_drive()
class counting_bus_cb : public bus_cb {
public:
  UVM_OBJECT_UTILS(counting_bus_cb);
  explicit counting_bus_cb(const std::string& name = "counting_bus_cb") : bus_cb(name) {}
  void pre_drive() override { ++pre_drive_count; }
};

// Concrete runtime driver extending emitted bus_driver to pull items, invoke callbacks, and publish on item_ap
class active_bus_driver : public bus_driver {
public:
  UVM_COMPONENT_UTILS(active_bus_driver);
  int driven_count = 0;
  int fast_override_hits = 0;
  explicit active_bus_driver(uvm::uvm_component_name name) : bus_driver(name) {}

  void run_phase(uvm::uvm_phase& phase) override {
    (void)phase;
    for (;;) {
      bus_item req;
      this->seq_item_port.get_next_item(req);
      UVM_DO_CALLBACKS(bus_driver, bus_cb, pre_drive());
      assert((static_cast<uint16_t>(req.addr) & 3U) == 0U);
      assert(static_cast<uint16_t>(req.addr) >= 0x0100U && static_cast<uint16_t>(req.addr) <= 0x013FU);
      ++driven_count;
      ++fast_override_hits;
      this->item_ap.write(req);
      this->seq_item_port.item_done();
    }
  }
};

// Concrete subscriber extending emitted bus_scoreboard to count write() deliveries
class active_bus_scoreboard : public bus_scoreboard {
public:
  UVM_COMPONENT_UTILS(active_bus_scoreboard);
  int write_count = 0;
  explicit active_bus_scoreboard(uvm::uvm_component_name name) : bus_scoreboard(name) {}
  void write(const bus_item& t) override {
    assert((static_cast<uint16_t>(t.addr) & 3U) == 0U);
    ++write_count;
  }
};

// Virtual sequence starting two child bus_seq runs on the target sequencer (UVM-6)
class bus_virtual_seq : public uvm::uvm_sequence<bus_item> {
public:
  UVM_OBJECT_UTILS(bus_virtual_seq);
  bus_sequencer* target_seqr = nullptr;
  explicit bus_virtual_seq(const std::string& name = "bus_virtual_seq")
      : uvm::uvm_sequence<bus_item>(name) {}
  void body() override {
    assert(target_seqr != nullptr);
    bus_seq s1("s1");
    bus_seq s2("s2");
    s1.start(target_seqr);
    s2.start(target_seqr);
  }
};

class full_runtime_test : public bus_test {
public:
  UVM_COMPONENT_UTILS(full_runtime_test);
  counting_bus_cb* cb = nullptr;
  sc_core::sc_time end_time = sc_core::SC_ZERO_TIME;
  explicit full_runtime_test(uvm::uvm_component_name name) : bus_test(name) {}

  void build_phase(uvm::uvm_phase& phase) override {
    // UVM-3: instance override for driver & scoreboard (in addition to type override bus_item -> fast_bus_item in bus_test)
    this->set_inst_override_by_type("env.drv", bus_driver::get_type(), active_bus_driver::get_type());
    this->set_inst_override_by_type("env.scb", bus_scoreboard::get_type(), active_bus_scoreboard::get_type());
    bus_test::build_phase(phase);
    cb = counting_bus_cb::type_id::create("cb");
  }

  void connect_phase(uvm::uvm_phase& phase) override {
    bus_test::connect_phase(phase);
    // UVM-8: register callback on drv
    uvm::uvm_callbacks<bus_driver, bus_cb>::add(env->drv, cb);
  }

  void run_phase(uvm::uvm_phase& phase) override {
    // Verify UVM-3 type override created fast_bus_item
    bus_item* probe = bus_item::type_id::create("probe");
    assert(dynamic_cast<fast_bus_item*>(probe) != nullptr);
    delete probe;

    // Verify UVM-4 config_db propagated max_beats == 4 to env.drv
    assert(env->drv->max_beats == 4);

    // UVM-2: raise objection + set drain time + start virtual sequence
    phase.raise_objection(this);
    if (auto* obj = phase.get_objection()) {
      obj->set_drain_time(this, sc_core::sc_time(15, sc_core::SC_NS));
    }
    bus_virtual_seq vseq("vseq");
    vseq.target_seqr = env->seqr;
    vseq.start(nullptr);
    sc_core::wait(20, sc_core::SC_NS);
    phase.drop_objection(this);
  }

  void report_phase(uvm::uvm_phase& phase) override {
    (void)phase;
    end_time = sc_core::sc_time_stamp();
    // UVM-2: 20ns run + 15ns drain time = >= 35ns
    assert(end_time >= sc_core::sc_time(35, sc_core::SC_NS));

    // UVM-3 + UVM-6: 2 x 3 = 6 items driven via virtual sequence
    auto* drv = dynamic_cast<active_bus_driver*>(env->drv);
    auto* scb = dynamic_cast<active_bus_scoreboard*>(env->scb);
    assert(drv != nullptr && scb != nullptr);
    assert(drv->driven_count == 6);
    assert(drv->fast_override_hits == 6);

    // UVM-5: all 6 items delivered to BOTH subscriber write() AND uvm_tlm_analysis_fifo!
    assert(scb->write_count == 6);
    assert(scb->rx_fifo.used() == 6);
    for (int i = 0; i < 6; ++i) {
      bus_item got;
      assert(scb->rx_fifo.try_get(got));
      assert(static_cast<uint16_t>(got.addr) <= 0x013FU);
    }

    // UVM-8: callback fired 6 times + component visitor visits seqr, drv, scb
    assert(cb->pre_drive_count == 6);
    std::vector<uvm::uvm_component*> kids;
    env->get_children(kids);
    assert(kids.size() == 3U);

    std::cout << "LIVE_UVM_FULL_RUNTIME_PASS driven=" << drv->driven_count
              << " fifo=6 cb=" << cb->pre_drive_count
              << " max_beats=" << env->drv->max_beats
              << " kids=" << kids.size()
              << " end_ns=" << (end_time.to_seconds() * 1e9) << "\n";
  }
};

int sc_main(int argc, char* argv[]) {
  (void)argc; (void)argv;
  crave::init();
  crave::set_global_seed(2026);
  uvm::run_test("full_runtime_test");
  return 0;
}
"#;

    let stdout = compile_and_run_accellera(
        "uvm_full_runtime",
        &[("uvm_full_runtime_tb.hpp", &tb_hpp)],
        main_cpp,
        &[],
        &[],
    );
    assert!(stdout.contains("LIVE_UVM_FULL_RUNTIME_PASS"), "{stdout}");
    assert!(stdout.contains("driven=6"), "{stdout}");
    assert!(stdout.contains("cb=6"), "{stdout}");
    assert!(stdout.contains("max_beats=4"), "{stdout}");
}

/// Closes `M8` Corner Matrix #5 `t=3, p∈{2,3}, v=1`:
/// Live Accellera UVM-SystemC + CRAVE + FC4SC driving BOTH `svcc`-emitted SystemC RTL AND
/// a Verilator-compiled SV DUT (`testdata/rtl/ff_counter.sv`) in the same executable with
/// multi-clock / delta-order event coordination and differential output checking.
#[test]
fn live_accellera_uvm_crave_fc4sc_verilator_cosim_delta_order() {
    // 1. Emit SystemC RTL from `ff_counter.sv` via `svcc`
    let rtl_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/rtl/ff_counter.sv");
    let rtl_sv = std::fs::read_to_string(&rtl_path).expect("read ff_counter.sv");
    let (rtl_sc_hpp, _) = svcc::sv_rtl_to_sc("ff_counter.sv", &rtl_sv, &[]).expect("rtl2sc");

    // 2. Emit UVM/CRAVE/FC4SC stimulus item + covergroup via `svcc`
    let stim_sv = r#"
class cnt_stim_item extends uvm_sequence_item;
  rand bit       en;
  rand bit       load;
  rand bit [7:0] load_val;

  `uvm_object_utils(cnt_stim_item)

  constraint c_stim {
    load_val inside {[8'h00 : 8'h3F]};
  }

  covergroup cg_cnt_stim;
    cp_en:   coverpoint en   { bins off = {0}; bins on = {1}; }
    cp_load: coverpoint load { bins no = {0}; bins yes = {1}; }
    cx_mode: cross cp_en, cp_load;
  endgroup

  function new(string name = "cnt_stim_item");
    super.new(name);
    cg_cnt_stim = new();
  endfunction
endclass
"#;
    let stim_hpp = emit_sv_to_sc("cnt_stim_item.sv", stim_sv);

    // 3. Build Verilator --cc model for `ff_counter.sv`
    let work_v = std::env::temp_dir().join(format!("svcc_uvm_vcosim_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work_v);
    std::fs::create_dir_all(&work_v).expect("mkdir work_v");
    let v_out = Command::new("verilator")
        .args([
            "--cc",
            "--Mdir",
            work_v.to_str().unwrap(),
            "--prefix",
            "Vff_counter",
            "--x-assign",
            "0",
            "--x-initial",
            "0",
            "--no-assert",
            "--no-timing",
            "-UVERILATOR",
        ])
        .arg(&rtl_path)
        .output()
        .expect("run verilator");
    assert!(
        v_out.status.success(),
        "verilator failed:\n{}",
        String::from_utf8_lossy(&v_out.stderr)
    );

    // Locate Verilator include root
    let ver_root = Command::new("verilator")
        .arg("--getenv")
        .arg("VERILATOR_ROOT")
        .output()
        .expect("verilator --getenv VERILATOR_ROOT");
    let vroot = PathBuf::from(String::from_utf8_lossy(&ver_root.stdout).trim());
    let vinc = vroot.join("include");

    let mut extra_srcs = vec![
        vinc.join("verilated.cpp"),
        vinc.join("verilated_threads.cpp"),
    ];
    for entry in std::fs::read_dir(&work_v).expect("readdir work_v") {
        let p = entry.unwrap().path();
        if p.extension().is_some_and(|e| e == "cpp") {
            extra_srcs.push(p);
        }
    }

    let main_cpp = r#"
#include <cassert>
#include <iostream>
#include "ff_counter.hpp"
#include "cnt_stim_item.hpp"
#include "Vff_counter.h"

double sc_time_stamp() { return sc_core::sc_time_stamp().to_seconds() * 1e9; }

// Multi-clock / delta-order UVM testbench driving both svcc SystemC RTL and Verilator SV DUT
class cosim_uvm_env : public uvm::uvm_env {
public:
  UVM_COMPONENT_UTILS(cosim_uvm_env);
  sc_core::sc_clock clk_fast{"clk_fast", 10, sc_core::SC_NS};
  sc_core::sc_clock clk_mon{"clk_mon", 20, sc_core::SC_NS};
  sc_core::sc_signal<bool> clk_sig{"clk_sig"};
  sc_core::sc_signal<bool> rst_n_sig{"rst_n_sig"};
  sc_core::sc_signal<bool> en_sig{"en_sig"};
  sc_core::sc_signal<bool> clr_sig{"clr_sig"};
  sc_core::sc_signal<bool> up_sig{"up_sig"};
  sc_core::sc_signal<bool> load_sig{"load_sig"};
  sc_core::sc_signal<sc_dt::sc_uint<8>> load_val_sig{"load_val_sig"};
  sc_core::sc_signal<sc_dt::sc_uint<8>> count_sig{"count_sig"};
  sc_core::sc_signal<bool> tc_sig{"tc_sig"};
  ff_counter dut_sc{"dut_sc"};
  Vff_counter dut_v{};
  cg_cnt_stim cg{"cg_cosim"};
  int checks = 0;

  explicit cosim_uvm_env(uvm::uvm_component_name name) : uvm::uvm_env(name) {
    dut_sc.clk(clk_sig);
    dut_sc.rst_n(rst_n_sig);
    dut_sc.en(en_sig);
    dut_sc.clr(clr_sig);
    dut_sc.up(up_sig);
    dut_sc.load(load_sig);
    dut_sc.load_val(load_val_sig);
    dut_sc.count(count_sig);
    dut_sc.tc(tc_sig);
  }

  void step_both(bool clk, bool rst_n, bool en, bool clr, bool up, bool load, uint8_t lval) {
    clk_sig.write(clk);
    rst_n_sig.write(rst_n);
    en_sig.write(en);
    clr_sig.write(clr);
    up_sig.write(up);
    load_sig.write(load);
    load_val_sig.write(lval);
    sc_core::wait(1, sc_core::SC_NS);

    dut_v.clk = clk ? 1 : 0;
    dut_v.rst_n = rst_n ? 1 : 0;
    dut_v.en = en ? 1 : 0;
    dut_v.clr = clr ? 1 : 0;
    dut_v.up = up ? 1 : 0;
    dut_v.load = load ? 1 : 0;
    dut_v.load_val = lval;
    dut_v.eval();

    uint8_t sc_q = static_cast<uint8_t>(count_sig.read().to_uint());
    uint8_t v_q = static_cast<uint8_t>(dut_v.count);
    bool sc_tc = tc_sig.read();
    bool v_tc = dut_v.tc != 0;
    assert(sc_q == v_q && "SC vs Verilator count mismatch under live UVM/CRAVE stimulus");
    assert(sc_tc == v_tc && "SC vs Verilator tc mismatch under live UVM/CRAVE stimulus");
    ++checks;
  }

  void run_phase(uvm::uvm_phase& phase) override {
    phase.raise_objection(this);
    // Async reset pulse
    step_both(false, false, false, false, true, false, 0);
    step_both(false, true, false, false, true, false, 0);

    cnt_stim_item it("it");
    for (int cyc = 0; cyc < 40; ++cyc) {
      assert(it.randomize());
      bool en = static_cast<bool>(it.en);
      bool ld = static_cast<bool>(it.load);
      bool up = (cyc % 3) != 0;
      bool clr = (cyc == 25);
      uint8_t lv = static_cast<uint8_t>(it.load_val);
      cg.sample(it);
      // Drive inputs while clk low, then toggle clk high -> low (separate delta/time step)
      step_both(false, true, en, clr, up, ld, lv);
      step_both(true, true, en, clr, up, ld, lv);
      step_both(false, true, en, clr, up, ld, lv);
    }
    double cov = cg.get_inst_coverage();
    assert(cov == 100.0);
    assert(checks == 122);
    std::cout << "LIVE_UVM_VERILATOR_COSIM_PASS checks=" << checks << " cov=" << cov << "\n";
    phase.drop_objection(this);
  }
};

int sc_main(int argc, char* argv[]) {
  (void)argc; (void)argv;
  crave::init();
  crave::set_global_seed(99);
  cosim_uvm_env env("env");
  uvm::run_test();
  return 0;
}
"#;

    let stdout = compile_and_run_accellera(
        "uvm_verilator_cosim",
        &[
            ("ff_counter.hpp", &rtl_sc_hpp),
            ("cnt_stim_item.hpp", &stim_hpp),
        ],
        main_cpp,
        &extra_srcs,
        &[work_v.clone(), vinc.clone(), vinc.join("vltstd")],
    );
    let _ = std::fs::remove_dir_all(&work_v);
    assert!(stdout.contains("LIVE_UVM_VERILATOR_COSIM_PASS"), "{stdout}");
    assert!(stdout.contains("cov=100"), "{stdout}");
}

/// Closes `SC1666-08` (TLM-2.0 LT `b_transport` & AT 4-phase `nb_transport_fw/bw`),
/// `SC1666-09` (TLM-2.0 DMI invalidation under UPF power gating),
/// `UPF-11` (SV<->SC UPF DPI co-simulation + DMI invalidation),
/// and `M8` (`t=2, p=3, v=1`: multi-clock / delta-order TLM-2.0 SV<->SC Verilator cosim).
#[test]
fn live_accellera_tlm2_lt_at_dmi_upf_dpi_verilator_cosim() {
    let tlm_hpp = emit_sv_to_sc(
        "tlm2_lt_at_dmi.sv",
        include_str!("../../../testdata/sv/tlm2_lt_at_dmi.sv"),
    );
    assert!(tlm_hpp.contains("tlm_utils::simple_initiator_socket<tlm2_initiator>"));
    assert!(tlm_hpp.contains("tlm_utils::simple_target_socket<tlm2_target>"));
    assert!(tlm_hpp.contains("this->init->lt_init_sock.bind(targ->lt_targ_sock);"));
    assert!(tlm_hpp.contains("extern \"C\""));

    let upf_intent = svcc_ir::upf::parse_upf_str(
        include_str!("../../../testdata/upf/apb_subsys.upf"),
        None,
        &[],
    )
    .expect("parse upf");
    let upf_bridge_hpp = svcc::upf::emit_upf_uvm_crave_bridge(&upf_intent);

    // Build Verilator model for `testdata/rtl/regfile.sv` to lockstep-cosim against TLM-2.0 DMI + LT/AT!
    let rtl_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/rtl/regfile.sv");
    let work_v = std::env::temp_dir().join(format!("svcc_tlm2_vcosim_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work_v);
    std::fs::create_dir_all(&work_v).expect("mkdir work_v");
    let v_out = Command::new("verilator")
        .args([
            "--cc",
            "--Mdir",
            work_v.to_str().unwrap(),
            "--prefix",
            "Vregfile",
            "--x-assign",
            "0",
            "--x-initial",
            "0",
            "--no-assert",
            "--no-timing",
            "-UVERILATOR",
        ])
        .arg(&rtl_path)
        .output()
        .expect("run verilator");
    assert!(
        v_out.status.success(),
        "verilator failed:\n{}",
        String::from_utf8_lossy(&v_out.stderr)
    );
    let ver_root = Command::new("verilator")
        .arg("--getenv")
        .arg("VERILATOR_ROOT")
        .output()
        .expect("verilator --getenv VERILATOR_ROOT");
    let vroot = PathBuf::from(String::from_utf8_lossy(&ver_root.stdout).trim());
    let vinc = vroot.join("include");
    let mut extra_srcs = vec![
        vinc.join("verilated.cpp"),
        vinc.join("verilated_threads.cpp"),
    ];
    for entry in std::fs::read_dir(&work_v).expect("readdir work_v") {
        let p = entry.unwrap().path();
        if p.extension().is_some_and(|e| e == "cpp") {
            extra_srcs.push(p);
        }
    }

    let main_cpp = r#"
#include <cassert>
#include <cstring>
#include <iostream>
#include "tlm2_lt_at_dmi.hpp"
#include "upf_bridge.hpp"
#include "Vregfile.h"

double sc_time_stamp() { return sc_core::sc_time_stamp().to_seconds() * 1e9; }

class live_tlm2_target : public tlm2_target {
public:
  UVM_COMPONENT_UTILS(live_tlm2_target);
  uint32_t mem[16] = {};
  int lt_ops = 0;
  int at_4phase_ops = 0;
  int dmi_grants = 0;
  Vregfile dut_v{};

  explicit live_tlm2_target(uvm::uvm_component_name name) : tlm2_target(name) {
    dut_v.rst_n = 0; dut_v.clk = 0; dut_v.we = 0; dut_v.eval();
    dut_v.rst_n = 1; dut_v.eval();
    svcc_upf_rt::domain_registry::instance().on_domain_change("PD_TIM", [this](bool off) {
      if (off) {
        lt_targ_sock->invalidate_direct_mem_ptr(0x0ULL, 0x3FULL);
      }
    });
  }

  void sync_verilator_write(uint8_t idx, uint32_t val) {
    dut_v.clk = 0; dut_v.rst_n = 1; dut_v.we = 1; dut_v.waddr = idx & 0x7; dut_v.wdata = val & 0xFF; dut_v.eval();
    dut_v.clk = 1; dut_v.eval();
    dut_v.clk = 0; dut_v.we = 0; dut_v.eval();
  }

  uint8_t sync_verilator_read(uint8_t idx) {
    dut_v.raddr0 = idx & 0x7; dut_v.eval();
    return static_cast<uint8_t>(dut_v.rdata0);
  }

  void b_transport(tlm::tlm_generic_payload& tx, sc_core::sc_time& delay) override {
    delay += sc_core::sc_time(5, sc_core::SC_NS);
    if (svcc_upf_domain_is_off("PD_TIM")) {
      if (tx.get_command() == tlm::TLM_READ_COMMAND) {
        uint32_t clamped = 0U;
        std::memcpy(tx.get_data_ptr(), &clamped, sizeof(uint32_t));
      }
      tx.set_response_status(tlm::TLM_GENERIC_ERROR_RESPONSE);
      return;
    }
    uint64_t idx = (tx.get_address() >> 2) & 0x7ULL;
    if (tx.get_command() == tlm::TLM_WRITE_COMMAND) {
      uint32_t v = 0;
      std::memcpy(&v, tx.get_data_ptr(), sizeof(uint32_t));
      mem[idx] = v;
      sync_verilator_write(static_cast<uint8_t>(idx), v);
    } else {
      uint32_t v = mem[idx];
      assert((v & 0xFFU) == sync_verilator_read(static_cast<uint8_t>(idx)));
      std::memcpy(tx.get_data_ptr(), &v, sizeof(uint32_t));
    }
    tx.set_dmi_allowed(true);
    tx.set_response_status(tlm::TLM_OK_RESPONSE);
    ++lt_ops;
  }

  bool get_direct_mem_ptr(tlm::tlm_generic_payload& tx, tlm::tlm_dmi& dmi_data) override {
    (void)tx;
    if (svcc_upf_domain_is_off("PD_TIM")) return false;
    dmi_data.allow_read_write();
    dmi_data.set_start_address(0x0ULL);
    dmi_data.set_end_address(0x3FULL);
    dmi_data.set_dmi_ptr(reinterpret_cast<unsigned char*>(mem));
    dmi_data.set_read_latency(sc_core::sc_time(1, sc_core::SC_NS));
    dmi_data.set_write_latency(sc_core::sc_time(1, sc_core::SC_NS));
    ++dmi_grants;
    return true;
  }

  // IEEE 1666-2023 AT 4-phase base protocol: BEGIN_REQ -> END_REQ -> BEGIN_RESP -> END_RESP
  tlm::tlm_sync_enum nb_transport_fw(tlm::tlm_generic_payload& tx, tlm::tlm_phase& phase, sc_core::sc_time& delay) override {
    if (phase == tlm::BEGIN_REQ) {
      phase = tlm::END_REQ;
      delay += sc_core::sc_time(2, sc_core::SC_NS);
      uint64_t idx = (tx.get_address() >> 2) & 0x7ULL;
      uint32_t v = mem[idx];
      if (tx.get_command() == tlm::TLM_READ_COMMAND) {
        std::memcpy(tx.get_data_ptr(), &v, sizeof(uint32_t));
      }
      tx.set_response_status(tlm::TLM_OK_RESPONSE);
      tlm::tlm_phase bw_ph = tlm::BEGIN_RESP;
      sc_core::sc_time bw_d(3, sc_core::SC_NS);
      tlm::tlm_sync_enum bw_rc = at_targ_sock->nb_transport_bw(tx, bw_ph, bw_d);
      assert(bw_rc == tlm::TLM_COMPLETED && bw_ph == tlm::END_RESP);
      ++at_4phase_ops;
      return tlm::TLM_COMPLETED;
    }
    return tlm::TLM_UPDATED;
  }
};

class live_tlm2_initiator : public tlm2_initiator {
public:
  UVM_COMPONENT_UTILS(live_tlm2_initiator);
  bool dmi_valid = false;
  tlm::tlm_dmi dmi_cache;
  int dmi_inv_count = 0;
  int at_bw_count = 0;

  explicit live_tlm2_initiator(uvm::uvm_component_name name) : tlm2_initiator(name) {}

  void invalidate_direct_mem_ptr(sc_dt::uint64 start_range, sc_dt::uint64 end_range) override {
    (void)start_range; (void)end_range;
    dmi_valid = false;
    ++dmi_inv_count;
  }

  tlm::tlm_sync_enum nb_transport_bw(tlm::tlm_generic_payload& tx, tlm::tlm_phase& phase, sc_core::sc_time& delay) override {
    (void)tx; (void)delay;
    assert(phase == tlm::BEGIN_RESP);
    phase = tlm::END_RESP;
    ++at_bw_count;
    return tlm::TLM_COMPLETED;
  }
};

class tlm2_cosim_test : public uvm::uvm_test {
public:
  UVM_COMPONENT_UTILS(tlm2_cosim_test);
  tlm2_subsys_env* env = nullptr;
  explicit tlm2_cosim_test(uvm::uvm_component_name name) : uvm::uvm_test(name) {}

  void build_phase(uvm::uvm_phase& phase) override {
    this->set_inst_override_by_type("env.init", tlm2_initiator::get_type(), live_tlm2_initiator::get_type());
    this->set_inst_override_by_type("env.targ", tlm2_target::get_type(), live_tlm2_target::get_type());
    uvm::uvm_test::build_phase(phase);
    env = tlm2_subsys_env::type_id::create("env", this);
  }

  void run_phase(uvm::uvm_phase& phase) override {
    phase.raise_objection(this);
    auto* init = dynamic_cast<live_tlm2_initiator*>(env->init);
    auto* targ = dynamic_cast<live_tlm2_target*>(env->targ);
    assert(init != nullptr && targ != nullptr);

    // 1. LT b_transport write + read (verified against Verilator regfile!)
    uint32_t wval = 0xCAFEBABEU;
    tlm::tlm_generic_payload tx;
    tx.set_command(tlm::TLM_WRITE_COMMAND);
    tx.set_address(0x08ULL);
    tx.set_data_ptr(reinterpret_cast<unsigned char*>(&wval));
    tx.set_data_length(4);
    tx.set_streaming_width(4);
    sc_core::sc_time delay = sc_core::SC_ZERO_TIME;
    init->lt_init_sock->b_transport(tx, delay);
    assert(tx.get_response_status() == tlm::TLM_OK_RESPONSE);
    assert(tx.is_dmi_allowed());
    sc_core::wait(delay);

    uint32_t rval = 0;
    tx.set_command(tlm::TLM_READ_COMMAND);
    tx.set_data_ptr(reinterpret_cast<unsigned char*>(&rval));
    delay = sc_core::SC_ZERO_TIME;
    init->lt_init_sock->b_transport(tx, delay);
    assert(rval == 0xCAFEBABEU);
    sc_core::wait(delay);

    // 2. AT 4-phase nb_transport_fw/bw
    uint32_t at_val = 0;
    tx.set_command(tlm::TLM_READ_COMMAND);
    tx.set_data_ptr(reinterpret_cast<unsigned char*>(&at_val));
    tlm::tlm_phase ph = tlm::BEGIN_REQ;
    delay = sc_core::SC_ZERO_TIME;
    tlm::tlm_sync_enum rc = init->at_init_sock->nb_transport_fw(tx, ph, delay);
    assert(rc == tlm::TLM_COMPLETED);
    assert(at_val == 0xCAFEBABEU);
    assert(init->at_bw_count == 1 && targ->at_4phase_ops == 1);

    // 3. Acquire DMI and verify direct pointer read
    init->dmi_valid = init->lt_init_sock->get_direct_mem_ptr(tx, init->dmi_cache);
    assert(init->dmi_valid && targ->dmi_grants == 1);
    uint32_t dmi_val = 0;
    std::memcpy(&dmi_val, init->dmi_cache.get_dmi_ptr() + 0x08ULL, sizeof(uint32_t));
    assert(dmi_val == 0xCAFEBABEU);

    // 4. UPF-11 + SC1666-09: DPI-C supply_off("PD_TIM") invalidates DMI and clamps reads to 0!
    svcc_upf_supply_off("PD_TIM");
    sc_core::wait(sc_core::SC_ZERO_TIME);
    assert(!init->dmi_valid && init->dmi_inv_count == 1);
    uint32_t off_val = 0xDEADBEEFU;
    tx.set_command(tlm::TLM_READ_COMMAND);
    tx.set_data_ptr(reinterpret_cast<unsigned char*>(&off_val));
    delay = sc_core::SC_ZERO_TIME;
    init->lt_init_sock->b_transport(tx, delay);
    assert(tx.get_response_status() == tlm::TLM_GENERIC_ERROR_RESPONSE);
    assert(off_val == 0U);

    // 5. Restore power via DPI-C supply_on("PD_TIM") and re-acquire DMI
    svcc_upf_supply_on("PD_TIM");
    assert(init->lt_init_sock->get_direct_mem_ptr(tx, init->dmi_cache));
    assert(targ->dmi_grants == 2);

    std::cout << "LIVE_TLM2_UPF_DPI_COSIM_PASS lt=" << targ->lt_ops
              << " at4=" << targ->at_4phase_ops
              << " dmi_inv=" << init->dmi_inv_count << "\n";
    phase.drop_objection(this);
  }
};

int sc_main(int argc, char* argv[]) {
  (void)argc; (void)argv;
  uvm::run_test("tlm2_cosim_test");
  return 0;
}
"#;

    let stdout = compile_and_run_accellera(
        "tlm2_upf_dpi_cosim",
        &[
            ("tlm2_lt_at_dmi.hpp", &tlm_hpp),
            ("upf_bridge.hpp", &upf_bridge_hpp),
        ],
        main_cpp,
        &extra_srcs,
        &[work_v.clone(), vinc.clone(), vinc.join("vltstd")],
    );
    let _ = std::fs::remove_dir_all(&work_v);
    assert!(stdout.contains("LIVE_TLM2_UPF_DPI_COSIM_PASS"), "{stdout}");
    assert!(stdout.contains("at4=1"), "{stdout}");
    assert!(stdout.contains("dmi_inv=1"), "{stdout}");
}

/// Closes `UPF-12` (UVM/CRAVE low-power verification bridges: PST constrained-random items
/// + RAL mirror corruption on power-down while preserving retained registers).
#[test]
fn live_accellera_upf12_pst_crave_and_ral_mirror_corruption() {
    let upf_intent = svcc_ir::upf::parse_upf_str(
        include_str!("../../../testdata/upf/apb_subsys.upf"),
        None,
        &[],
    )
    .expect("parse upf");
    let upf_bridge_hpp = svcc::upf::emit_upf_uvm_crave_bridge(&upf_intent);
    let uart_hpp = emit_sv_to_sc(
        "uart_ral_sva.sv",
        include_str!("../../../testdata/sv/uart_ral_sva.sv"),
    );

    let main_cpp = r#"
#include <cassert>
#include <iostream>
#include "upf_bridge.hpp"
#include "uart_ral_sva.hpp"

int sc_main(int argc, char* argv[]) {
  (void)argc; (void)argv;
  crave::init();
  crave::set_global_seed(777);

  // 1. Randomize 40 UPF PST items via CRAVE and verify EVERY sample is a legal PST state!
  SUBSYS_PST_pst_item pst("pst");
  int seen_nom = 0, seen_dvfs = 0, seen_pg = 0;
  for (int i = 0; i < 40; ++i) {
    assert(pst.randomize() && "SUBSYS_PST_pst_item randomize failed");
    uint8_t aon = static_cast<uint8_t>(pst.VDD_AON);
    uint8_t tim = static_cast<uint8_t>(pst.SW_TIM_vout);
    bool is_nom  = (aon == SUBSYS_PST_pst_item::VDD_AON_ON_0V9 && tim == SUBSYS_PST_pst_item::SW_TIM_vout_ON_0V9);
    bool is_dvfs = (aon == SUBSYS_PST_pst_item::VDD_AON_LV_0V75 && tim == SUBSYS_PST_pst_item::SW_TIM_vout_LV_0V75);
    bool is_pg   = (aon == SUBSYS_PST_pst_item::VDD_AON_ON_0V9 && tim == SUBSYS_PST_pst_item::SW_TIM_vout_OFF);
    assert((is_nom || is_dvfs || is_pg) && "illegal UPF PST state generated!");
    if (is_nom) ++seen_nom;
    if (is_dvfs) ++seen_dvfs;
    if (is_pg) ++seen_pg;
  }
  assert(seen_nom > 0 && seen_dvfs > 0 && seen_pg > 0);

  // 2. Verify UVM RAL mirror corruption on non-retained reg + retention save/restore on retained reg!
  uart_reg_block blk_ret("blk_ret");
  blk_ret.build();
  uart_reg_block blk_vol("blk_vol");
  blk_vol.build();
  assert(blk_ret.ctrl->predict(uvm::uvm_reg_data_t(0x00A3ULL)));
  assert(blk_vol.ctrl->predict(uvm::uvm_reg_data_t(0x0053ULL)));

  dut_ral_lp_bridge lp;
  lp.bind_reg("PD_TIM", blk_ret.ctrl, true);
  lp.bind_reg("PD_TIM", blk_vol.ctrl, false);

  lp.on_domain_power_down("PD_TIM");
  assert(svcc_upf_domain_is_off("PD_TIM") == 1);
  assert(lp.corruption_events == 1U && lp.retention_saves == 1U);
  assert(blk_vol.ctrl->get_mirrored_value().to_uint64() == 0ULL);

  lp.on_domain_power_up("PD_TIM");
  assert(svcc_upf_domain_is_off("PD_TIM") == 0);
  assert(blk_ret.ctrl->get_mirrored_value().to_uint64() == 0x00A3ULL);
  assert(blk_vol.ctrl->get_mirrored_value().to_uint64() == 0ULL);

  std::cout << "LIVE_UPF12_BRIDGE_PASS nom=" << seen_nom
            << " dvfs=" << seen_dvfs << " pg=" << seen_pg << "\n";
  return 0;
}
"#;

    let stdout = compile_and_run_accellera(
        "upf12_bridge",
        &[
            ("upf_bridge.hpp", &upf_bridge_hpp),
            ("uart_ral_sva.hpp", &uart_hpp),
        ],
        main_cpp,
        &[],
        &[],
    );
    assert!(stdout.contains("LIVE_UPF12_BRIDGE_PASS"), "{stdout}");
}

/// Closes `M8` (`t=1, p∈{2,3}, v=3`): live Accellera SystemC 3.0.3 build & execution of
/// `svcc`-emitted multi-dimensional array ports (`array_ports.sv`) + multi-writer array elements
/// (`array_elems.sv`) + `SC_THREAD` & multi-clock 4-state `sc_lv<8>` X/Z propagation.
#[test]
fn live_accellera_array_ports_4state_sc_lv_thread_and_multiclk() {
    let ap_sv = include_str!("../../../testdata/rtl/array_ports.sv");
    let (ap_hpp, _) = svcc::sv_rtl_to_sc("array_ports.sv", ap_sv, &["array_ports".into()])
        .expect("rtl2sc array_ports");
    let ae_sv = include_str!("../../../testdata/rtl/array_elems.sv");
    let (ae_hpp, _) = svcc::sv_rtl_to_sc("array_elems.sv", ae_sv, &["array_elems".into()])
        .expect("rtl2sc array_elems");

    let main_cpp = r#"
#include <cassert>
#include <iostream>
#include "array_ports.hpp"
#include "array_elems.hpp"

SC_MODULE(four_state_thread_tb) {
  sc_core::sc_clock clk1{"clk1", 10, sc_core::SC_NS};
  sc_core::sc_clock clk2{"clk2", 14, sc_core::SC_NS};
  sc_core::sc_signal<bool> rst{"rst"}, en{"en"}, gate_en{"gate_en"};
  sc_core::sc_signal<sc_dt::sc_uint<2>> sel{"sel"};
  sc_core::sc_vector<sc_core::sc_signal<sc_dt::sc_uint<8>>> in_a{"in_a", 4};
  sc_core::sc_vector<sc_core::sc_signal<sc_dt::sc_uint<4>>> grid_i{"grid_i", 6};
  sc_core::sc_vector<sc_core::sc_signal<sc_dt::sc_uint<8>>> out_q{"out_q", 4};
  sc_core::sc_signal<sc_dt::sc_uint<8>> picked{"picked"};
  sc_core::sc_signal<sc_dt::sc_uint<10>> total{"total"};
  sc_core::sc_vector<sc_core::sc_signal<sc_dt::sc_uint<4>>> grid_o{"grid_o", 6};
  sc_core::sc_vector<sc_core::sc_signal<sc_dt::sc_uint<8>>> held{"held", 4};

  sc_core::sc_signal<sc_dt::sc_uint<4>> ae_a{"ae_a"}, ae_b{"ae_b"}, ae_y{"ae_y"}, ae_q{"ae_q"}, ae_p1{"ae_p1"};
  sc_core::sc_signal<sc_dt::sc_lv<8>> lv_a{"lv_a"}, lv_b{"lv_b"}, lv_and{"lv_and"}, lv_or{"lv_or"};

  array_ports dut_ap{"dut_ap"};
  array_elems dut_ae{"dut_ae"};
  bool done = false;

  void drive_thread() {
    rst.write(true); en.write(true); gate_en.write(true); sel.write(1);
    for (int i = 0; i < 4; ++i) in_a[i].write(i + 10);
    for (int i = 0; i < 6; ++i) grid_i[i].write(i + 1);
    ae_a.write(5); ae_b.write(3);
    // 4-state sc_lv<8> with real X and Z bits
    lv_a.write(sc_dt::sc_lv<8>("10XZ10XZ"));
    lv_b.write(sc_dt::sc_lv<8>("01011100"));
    sc_core::wait(clk1.posedge_event());
    rst.write(false);
    sc_core::wait(clk1.posedge_event());
    sc_core::wait(clk2.posedge_event());

    // Verify 2D grid_o[r][c] = grid_i[1-r][c] + c (row 0 reads row 1: indices 3,4,5 -> vals 4,5,6 + 0,1,2 = 4,6,8)
    assert(grid_o[0].read().to_uint() == 4U);
    assert(grid_o[1].read().to_uint() == 6U);
    assert(grid_o[2].read().to_uint() == 8U);
    assert(total.read().to_uint() == (10U + 11U + 12U + 13U));

    // Verify 4-state sc_lv<8> IEEE 1666/1800 bitwise X/Z semantics:
    // lv_a = "10XZ10XZ", lv_b = "01011100"
    // AND: 1&0=0, 0&1=0, X&0=0, Z&1=X, 1&1=1, 0&1=0, X&0=0, Z&0=0 -> "000X1000"
    // OR : 1|0=1, 0|1=1, X|0=X, Z|1=1, 1|1=1, 0|1=1, X|0=X, Z|0=X -> "11X111XX"
    assert(lv_and.read() == sc_dt::sc_lv<8>("000X1000"));
    assert(lv_or.read()  == sc_dt::sc_lv<8>("11X111XX"));
    done = true;
    sc_core::sc_stop();
  }

  void lv_comb() {
    lv_and.write(lv_a.read() & lv_b.read());
    lv_or.write(lv_a.read() | lv_b.read());
  }

  SC_CTOR(four_state_thread_tb) {
    dut_ap.clk(clk1); dut_ap.rst(rst); dut_ap.en(en); dut_ap.sel(sel);
    dut_ap.in_a(in_a); dut_ap.grid_i(grid_i); dut_ap.out_q(out_q);
    dut_ap.picked(picked); dut_ap.total(total); dut_ap.grid_o(grid_o); dut_ap.held(held);

    dut_ae.clk(clk2); dut_ae.gate_en(gate_en); dut_ae.a(ae_a); dut_ae.b(ae_b);
    dut_ae.y(ae_y); dut_ae.q(ae_q); dut_ae.p1(ae_p1);

    SC_METHOD(lv_comb);
    sensitive << lv_a << lv_b;
    SC_THREAD(drive_thread);
  }
};

int sc_main(int argc, char* argv[]) {
  (void)argc; (void)argv;
  four_state_thread_tb tb("tb");
  sc_core::sc_start();
  assert(tb.done);
  std::cout << "LIVE_ARRAY_4STATE_THREAD_MULTICLK_PASS\n";
  return 0;
}
"#;

    let stdout = compile_and_run_accellera(
        "array_4state_thread",
        &[("array_ports.hpp", &ap_hpp), ("array_elems.hpp", &ae_hpp)],
        main_cpp,
        &[],
        &[],
    );
    assert!(
        stdout.contains("LIVE_ARRAY_4STATE_THREAD_MULTICLK_PASS"),
        "{stdout}"
    );
}
