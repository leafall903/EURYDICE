use super::*;

#[test]
fn covdump_outputs_are_deterministic_and_sorted() {
    let nodes = vec![
        CovNodeEntry {
            class: "STUStatescriptStateWait".to_owned(),
            stub: false,
        },
        CovNodeEntry {
            class: "STUStatescriptPresentationState".to_owned(),
            stub: true,
        },
        CovNodeEntry {
            class: "STUStatescriptPresentationState".to_owned(),
            stub: true,
        },
    ];
    assert_eq!(
        format_covdump_nodes(&nodes),
        "STUStatescriptPresentationState\tstub\nSTUStatescriptStateWait\n"
    );

    let ops = vec![
        CovOpEntry {
            opcode: 12,
            name: "Add".to_owned(),
            status: "ok".to_owned(),
        },
        CovOpEntry {
            opcode: 3,
            name: "LoadConst".to_owned(),
            status: "ok".to_owned(),
        },
    ];
    assert_eq!(format_covdump_ops(&ops), "3\tLoadConst\tok\n12\tAdd\tok\n");

    let cvars = vec![
        CovCvarEntry {
            class: "STUConfigVarZ".to_owned(),
            status: "ok".to_owned(),
            site: "expr".to_owned(),
            role: "target".to_owned(),
        },
        CovCvarEntry {
            class: "STUConfigVarA".to_owned(),
            status: "stub".to_owned(),
            site: "node".to_owned(),
            role: "owner".to_owned(),
        },
    ];
    assert_eq!(
        format_covdump_cvars(&cvars),
        "STUConfigVarA\tstub\tnode\towner\nSTUConfigVarZ\tok\texpr\ttarget\n"
    );
}

#[test]
fn fieldcov_aggregates_present_total_nondefault_and_distinct() {
    let mut records = vec![
        FieldRecord {
            hero: "alpha".to_owned(),
            asset: "003:1".to_owned(),
            class: "STUActionModifyHealth".to_owned(),
            field: "m_amount|m_12345678@10".to_owned(),
            value: "0".to_owned(),
            default_value: Some("0".to_owned()),
            is_const_var: true,
        },
        FieldRecord {
            hero: "alpha".to_owned(),
            asset: "003:2".to_owned(),
            class: "STUActionModifyHealth".to_owned(),
            field: "m_amount|m_12345678@10".to_owned(),
            value: "50".to_owned(),
            default_value: Some("0".to_owned()),
            is_const_var: true,
        },
        FieldRecord {
            hero: "beta".to_owned(),
            asset: "003:3".to_owned(),
            class: "STUActionModifyHealth".to_owned(),
            field: "m_amount|m_12345678@10".to_owned(),
            value: "50".to_owned(),
            default_value: Some("0".to_owned()),
            is_const_var: true,
        },
        FieldRecord {
            hero: "beta".to_owned(),
            asset: "003:4".to_owned(),
            class: "STUActionModifyHealth".to_owned(),
            field: "m_amount|m_12345678@10".to_owned(),
            value: "120".to_owned(),
            default_value: Some("0".to_owned()),
            is_const_var: true,
        },
    ];
    // Boundary: default matches non-zero value -> present=true, nondefault=false.
    records.push(FieldRecord {
        hero: "gamma".to_owned(),
        asset: "003:5".to_owned(),
        class: "STUActionModifyHealth".to_owned(),
        field: "m_amount|m_12345678@10".to_owned(),
        value: "1".to_owned(),
        default_value: Some("1".to_owned()),
        is_const_var: false,
    });
    let tsv = aggregate_fieldcov(&records);
    let lines: Vec<&str> = tsv.lines().collect();
    assert_eq!(
        lines[0],
        "class\tfield\tpresent\ttotal\theroes\texample\tnondefault\tdistinct\tvalues"
    );
    assert_eq!(
        lines[1],
        "STUActionModifyHealth\tm_amount|m_12345678@10\t4\t5\talpha;beta\t003:2\t3\t2\t50 120"
    );
}

#[test]
fn fieldcov_caps_distinct_values_with_plus_suffix() {
    let records: Vec<FieldRecord> = (1..=205)
        .map(|n| FieldRecord {
            hero: "alpha".to_owned(),
            asset: format!("003:{n:X}"),
            class: "STUTest".to_owned(),
            field: "m_id".to_owned(),
            value: n.to_string(),
            default_value: None,
            is_const_var: false,
        })
        .collect();
    let tsv = aggregate_fieldcov(&records);
    let row = tsv.lines().nth(1).unwrap_or_default();
    let cols: Vec<&str> = row.split('\t').collect();
    assert_eq!(cols[2], "205");
    assert_eq!(cols[3], "205");
    assert_eq!(cols[6], "205");
    assert_eq!(cols[7], "200+");
}

#[test]
fn statecov_flags_never_begun_plausible_and_needs_target_states() {
    let mut graph = CovGraph {
        id: 0x100,
        heroes: BTreeSet::from(["alpha".to_owned()]),
        entries: BTreeSet::from([0]),
        ..CovGraph::default()
    };
    graph.nodes.insert(
        0,
        CovNode {
            pos: 0,
            class: "STUEntry".to_owned(),
            title: "Entry".to_owned(),
            is_state: false,
            client_only: false,
        },
    );
    graph.nodes.insert(
        1,
        CovNode {
            pos: 1,
            class: "STUWait".to_owned(),
            title: "Wait".to_owned(),
            is_state: true,
            client_only: false,
        },
    );
    graph.nodes.insert(
        2,
        CovNode {
            pos: 2,
            class: "STUHitEnemy".to_owned(),
            title: "On Enemy Hit".to_owned(),
            is_state: true,
            client_only: false,
        },
    );
    graph.nodes.insert(
        3,
        CovNode {
            pos: 3,
            class: "STUOrphan".to_owned(),
            title: "Orphan".to_owned(),
            is_state: true,
            client_only: false,
        },
    );
    graph.edges.insert(0, BTreeSet::from([1, 2]));

    let mut graphs = BTreeMap::new();
    graphs.insert(0x100, graph);
    let launches = BTreeMap::new();
    let begun = BTreeMap::new();

    let report = analyze_statecov(&graphs, &launches, &begun);
    let by_node: BTreeMap<i32, &StateCovRow> = report.rows.iter().map(|r| (r.node, r)).collect();

    assert_eq!(by_node[&1].reach, "PLAUSIBLE");
    assert!(!by_node[&1].reached);
    assert_eq!(by_node[&1].path, "n0 Entry > n1 Wait");

    assert_eq!(by_node[&2].reach, "NEEDS-TARGET");
    assert!(!by_node[&2].reached);

    assert_eq!(by_node[&3].reach, "NO-PATH");
    assert!(!by_node[&3].reached);

    let sum = &report.summaries["alpha"];
    assert_eq!(sum.own, 3);
    assert_eq!(sum.own_reached, 0);
    assert_eq!(sum.own_plausible, 1);
    assert_eq!(sum.own_plausible_reached, 0);
}

#[test]
fn statecov_parses_script_coverage_json_capture_observations() {
    let capture = r#"{"schema_version":1,"observations":[{"graph":256,"node":1,"client_scope_skipped":false},{"graph":256,"node":2,"client_scope_skipped":true}]}"#;
    let obs = parse_capture_observations(capture);
    assert_eq!(obs.get(&(256, 1)), Some(&1));
    assert_eq!(obs.get(&(256, 2)), Some(&1));
    assert_eq!(obs.len(), 2);
}

#[test]
fn statecov_excludes_client_only_subtrees_and_graphs() {
    let mut g_parent = CovGraph {
        id: 0x10,
        heroes: BTreeSet::from(["alpha".to_owned()]),
        entries: BTreeSet::from([0]),
        ..CovGraph::default()
    };
    g_parent.nodes.insert(
        0,
        CovNode {
            pos: 0,
            class: "STUEntry".to_owned(),
            title: "Entry".to_owned(),
            is_state: false,
            client_only: false,
        },
    );
    g_parent.nodes.insert(
        1,
        CovNode {
            pos: 1,
            class: "STUClientFx".to_owned(),
            title: "ClientFx".to_owned(),
            is_state: true,
            client_only: true,
        },
    );
    g_parent.nodes.insert(
        2,
        CovNode {
            pos: 2,
            class: "STUUnderClient".to_owned(),
            title: "UnderClient".to_owned(),
            is_state: true,
            client_only: false,
        },
    );
    g_parent.edges.insert(0, BTreeSet::from([1]));
    g_parent.edges.insert(1, BTreeSet::from([2]));

    let mut g_child = CovGraph {
        id: 0x20,
        heroes: BTreeSet::from(["alpha".to_owned()]),
        entries: BTreeSet::from([0]),
        ..CovGraph::default()
    };
    g_child.nodes.insert(
        0,
        CovNode {
            pos: 0,
            class: "STUChildState".to_owned(),
            title: "Child".to_owned(),
            is_state: true,
            client_only: false,
        },
    );

    let mut graphs = BTreeMap::new();
    graphs.insert(0x10, g_parent);
    graphs.insert(0x20, g_child);
    let mut launches = BTreeMap::new();
    launches.insert(
        0x20,
        vec![GraphLaunch {
            parent: Some(0x10),
            nodes: vec![1],
        }],
    );

    let report = analyze_statecov(&graphs, &launches, &BTreeMap::new());
    for row in &report.rows {
        assert_eq!(
            row.reach, "CLIENT-ONLY",
            "expected CLIENT-ONLY for node {}:{}",
            row.graph, row.node
        );
    }
    assert_eq!(report.summaries["alpha"].own, 0);
}

#[test]
fn wscov_reports_per_file_and_aggregate_bind_rates() {
    let cat = WsCatalogue {
        events: BTreeSet::from(["ongoing - global".to_owned()]),
        actions: BTreeSet::from(["set global variable".to_owned()]),
        values: BTreeSet::new(),
    };
    let ok_script = r#"
rule("Init")
{
    event
    {
        Ongoing - Global;
    }
    actions
    {
        Set Global Variable(A, 1);
    }
}
"#;
    let partial_script = r#"
rule("Partial")
{
    event
    {
        Ongoing - Global;
    }
    actions
    {
        Unknown Action(A);
    }
}
disabled rule("Ignored")
{
    event
    {
        Missing Event;
    }
}
"#;
    let broken_script = "rule(\"Broken\" { event {";

    let reports = vec![
        analyze_ws_script("ok.txt", ok_script, &cat),
        analyze_ws_script("partial.txt", partial_script, &cat),
        analyze_ws_script("broken.txt", broken_script, &cat),
    ];
    let agg = aggregate_wscov(reports);
    assert_eq!(agg.scripts, 3);
    assert_eq!(agg.parsed, 2);
    assert_eq!(agg.full, 1);
    assert_eq!(agg.bound_rules, 1);
    assert_eq!(agg.total_rules, 2);
    assert_eq!(agg.missing_weighted.get("action: Unknown Action"), Some(&1));

    let text = format_wscov_report(&agg, true, 10, "");
    assert!(text.contains("ok.txt       rules 1/1"));
    assert!(text.contains("partial.txt  rules 0/1"));
    assert!(text.contains("broken.txt   PARSE"));
    assert!(text.contains("scripts 3, parsed 2, bind+compile fully 1; rules bound 1/2 (50.0%)"));
}
