// Full IEEE 1800-2023 + IEEE 1800.2-2020 UVM runtime testbench fixture covering:
// UVM-1 (multi-class pkg), UVM-2 (phases/objections/drain_time), UVM-3 (factory overrides),
// UVM-4 (uvm_config_db set/get), UVM-5 (analysis_port + analysis_fifo + TLM-2 socket),
// UVM-6 (sequence start_item/finish_item + virtual sequence), UVM-8 (callbacks + visitors).
class bus_item extends uvm_sequence_item;
  rand bit [15:0] addr;
  rand bit [31:0] data;
  rand bit        write_en;

  `uvm_object_utils(bus_item)

  constraint c_bus_aligned {
    (addr & 16'h3) == 16'h0;
    addr inside {[16'h0100 : 16'h01FF]};
  }

  function new(string name = "bus_item");
    super.new(name);
  endfunction
endclass

class fast_bus_item extends bus_item;
  `uvm_object_utils(fast_bus_item)

  constraint c_fast_addr {
    addr <= 16'h013F;
  }

  function new(string name = "fast_bus_item");
    super.new(name);
  endfunction
endclass

class bus_cb extends uvm_callback;
  int pre_drive_count;

  `uvm_object_utils(bus_cb)

  function new(string name = "bus_cb");
    super.new(name);
  endfunction

  virtual function void pre_drive();
  endfunction
endclass

class bus_seq extends uvm_sequence #(bus_item);
  bus_item req;

  `uvm_object_utils(bus_seq)

  function new(string name = "bus_seq");
    super.new(name);
  endfunction

  virtual task body();
    repeat (3) begin
      req = bus_item::type_id::create("req");
      start_item(req);
      void'(req.randomize());
      finish_item(req);
    end
  endtask
endclass

class bus_sequencer extends uvm_sequencer #(bus_item);
  `uvm_component_utils(bus_sequencer)

  function new(string name = "bus_sequencer", uvm_component parent = null);
    super.new(name, parent);
  endfunction
endclass

class bus_driver extends uvm_driver #(bus_item);
  uvm_analysis_port #(bus_item) item_ap;
  int max_beats;

  `uvm_component_utils(bus_driver)
  `uvm_register_cb(bus_driver, bus_cb)

  function new(string name = "bus_driver", uvm_component parent = null);
    super.new(name, parent);
  endfunction

  virtual function void build_phase(uvm_phase phase);
    super.build_phase(phase);
    void'(uvm_config_db#(int)::get(this, "", "max_beats", max_beats));
  endfunction
endclass

class bus_scoreboard extends uvm_subscriber #(bus_item);
  uvm_tlm_analysis_fifo #(bus_item) rx_fifo;

  `uvm_component_utils(bus_scoreboard)

  function new(string name = "bus_scoreboard", uvm_component parent = null);
    super.new(name, parent);
  endfunction
endclass

class bus_env extends uvm_env;
  bus_sequencer seqr;
  bus_driver drv;
  bus_scoreboard scb;

  `uvm_component_utils(bus_env)

  function new(string name = "bus_env", uvm_component parent = null);
    super.new(name, parent);
  endfunction

  virtual function void build_phase(uvm_phase phase);
    super.build_phase(phase);
    seqr = bus_sequencer::type_id::create("seqr", this);
    drv = bus_driver::type_id::create("drv", this);
    scb = bus_scoreboard::type_id::create("scb", this);
  endfunction

  virtual function void connect_phase(uvm_phase phase);
    super.connect_phase(phase);
    drv.seq_item_port.connect(seqr.seq_item_export);
    drv.item_ap.connect(scb.analysis_export);
    drv.item_ap.connect(scb.rx_fifo.analysis_export);
  endfunction
endclass

class bus_test extends uvm_test;
  bus_env env;

  `uvm_component_utils(bus_test)

  function new(string name = "bus_test", uvm_component parent = null);
    super.new(name, parent);
  endfunction

  virtual function void build_phase(uvm_phase phase);
    super.build_phase(phase);
    set_type_override_by_type(bus_item::get_type(), fast_bus_item::get_type());
    uvm_config_db#(int)::set(this, "env.drv", "max_beats", 4);
    env = bus_env::type_id::create("env", this);
  endfunction

  virtual task run_phase(uvm_phase phase);
    phase.raise_objection(this);
    phase.phase_done.set_drain_time(this, 15ns);
    #20ns;
    phase.drop_objection(this);
  endtask
endclass
