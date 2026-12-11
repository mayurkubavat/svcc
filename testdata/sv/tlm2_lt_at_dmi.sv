// IEEE 1666-2023 TLM-2.0 LT (b_transport), AT 4-phase (nb_transport_fw/bw),
// and DMI invalidation under UPF power gating (SC1666-08, SC1666-09, UPF-11).
import "DPI-C" function void svcc_upf_supply_off(input string domain);
import "DPI-C" function void svcc_upf_supply_on(input string domain);
import "DPI-C" function int  svcc_upf_domain_is_off(input string domain);

class tlm2_initiator extends uvm_component;
  uvm_tlm_b_initiator_socket #(uvm_tlm_generic_payload) lt_init_sock;
  uvm_tlm_nb_initiator_socket #(uvm_tlm_generic_payload) at_init_sock;

  `uvm_component_utils(tlm2_initiator)

  function new(string name = "tlm2_initiator", uvm_component parent = null);
    super.new(name, parent);
  endfunction
endclass

class tlm2_target extends uvm_component;
  uvm_tlm_b_target_socket #(uvm_tlm_generic_payload) lt_targ_sock;
  uvm_tlm_nb_target_socket #(uvm_tlm_generic_payload) at_targ_sock;

  `uvm_component_utils(tlm2_target)

  function new(string name = "tlm2_target", uvm_component parent = null);
    super.new(name, parent);
  endfunction
endclass

class tlm2_subsys_env extends uvm_env;
  tlm2_initiator init;
  tlm2_target    targ;

  `uvm_component_utils(tlm2_subsys_env)

  function new(string name = "tlm2_subsys_env", uvm_component parent = null);
    super.new(name, parent);
  endfunction

  virtual function void build_phase(uvm_phase phase);
    super.build_phase(phase);
    init = tlm2_initiator::type_id::create("init", this);
    targ = tlm2_target::type_id::create("targ", this);
  endfunction

  virtual function void connect_phase(uvm_phase phase);
    super.connect_phase(phase);
    init.lt_init_sock.connect(targ.lt_targ_sock);
    init.at_init_sock.connect(targ.at_targ_sock);
  endfunction
endclass
