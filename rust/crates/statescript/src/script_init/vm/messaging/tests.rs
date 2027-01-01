use super::*;
use crate::script_init::{
    EmptyWorld, MAX_INIT_WORK, RoomBodyIdentity,
    tests::{graph, json, node, store, var},
};

#[test]
fn nested_receiver_fault_restores_the_callers_context_before_returning() {
    let entry = node(
        0,
        "STUStatescriptEntryGameMessage",
        None,
        json!({
            "m_gameMessage":{"m_gameMessage":"0x0240000000000301"},
            "m_params":[{"m_B5051BCE":"0x0A40000000000009","m_out_Var":var(29,false)}]
        }),
    );
    let graphs = store(vec![graph(1, vec![entry], json!([]), json!([0]))]);
    let mut machine = Machine::new(44, Variables::new(), 0, MAX_INIT_WORK).unwrap();
    let mut world = EmptyWorld;
    let mut vm = Vm::new(&graphs, &mut world, &mut machine);
    vm.start(vec![Root::new(1, 1), Root::new(2, 1)]).unwrap();

    // Inject an outer callback at the VM boundary. Never resume a halted Component.
    let outer = Arc::new(Variables::from([(9, Value::Integer(17))]));
    let body = RoomBodyIdentity {
        wire: 51,
        generation: 3,
    };
    vm.parameters = Some(Arc::clone(&outer));
    vm.health_context.source_body = Some(body);
    vm.settled_damage_receiver = Some(2);
    vm.machine.work_left = 0;
    let inner = Variables::from([(9, Value::Integer(23))]);
    let result = vm.deliver(
        1,
        0,
        Some(52),
        Arc::new(inner),
        HostHealthContext::default(),
        false,
    );
    assert!(matches!(
        result,
        Err(InitFault::WorkBudget {
            operation: "plug traversal",
            ..
        })
    ));
    assert_eq!(
        vm.machine.value(VarKey::Instance(1, 29), None),
        Value::Integer(23)
    );
    assert!(Arc::ptr_eq(vm.parameters.as_ref().unwrap(), &outer));
    assert_eq!(vm.health_context.source_body, Some(body));
    assert_eq!(vm.settled_damage_receiver, Some(2));

    // A second entry cannot inherit a missing argument from either context.
    vm.machine.work_left = MAX_INIT_WORK;
    vm.deliver(
        1,
        0,
        Some(53),
        Arc::default(),
        HostHealthContext::default(),
        true,
    )
    .unwrap();
    assert_eq!(vm.machine.value(VarKey::Instance(1, 29), None), Value::Null);
    assert!(Arc::ptr_eq(vm.parameters.as_ref().unwrap(), &outer));
    assert_eq!(vm.health_context.source_body, Some(body));
    assert_eq!(vm.settled_damage_receiver, Some(2));
}
