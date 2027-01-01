use super::*;

    fn sample_dispatch(
        req_id: &str,
        node: &str,
        model: &str,
        parent: Option<&str>,
        agent: Option<&str>,
    ) -> SwarmEvent {
        SwarmEvent::Dispatch {
            ts_ms: 1_700_000_000_000,
            request_id: req_id.to_string(),
            correlation_id: None,
            parent_request_id: parent.map(str::to_string),
            orchestrator: "Antigravity".to_string(),
            agent_name: agent.map(str::to_string),
            node: node.to_string(),
            backend: BackendKind::Unsloth,
            model: model.to_string(),
            asked_model: format!("{node}/{model}"),
            task_type: Some("code".to_string()),
            peer_access: None,
            route_reason: Some("test route".to_string()),
            attempt: Some(1),
            prompt_preview: format!("Prompt for {req_id}"),
            system_preview: Some("System instructions".to_string()),
            stream: true,
            trace_id: Some(format!("trace-{req_id}")),
            span_id: None,
        }
    }

    fn peer_dispatch(id: &str, person: &str, counts: Option<(u16, u16)>) -> SwarmEvent {
        let mut event = sample_dispatch(id, "local", "shared-model", None, None);
        if let SwarmEvent::Dispatch { orchestrator, task_type, peer_access, .. } = &mut event {
            *orchestrator = format!("Thisbe · {person}");
            *task_type = Some("peer".into());
            *peer_access = counts.map(|(nodes, models)| murmur_core::PeerAccess { nodes, models });
        }
        event
    }

    #[test]
    fn peer_card_and_hover_exclude_the_six_node_host_even_when_alone() {
        let mut snapshot = crate::app::build_demo_live_state().snapshot.unwrap();
        let mut remote = snapshot.remote_nodes[0].clone();
        remote.online = true;
        snapshot.remote_nodes = (1..=5).map(|n| {
            remote.name = format!("remote-{n}");
            remote.clone()
        }).collect();
        assert_eq!(count_online_nodes(Some(&snapshot), true), 6);
        let mut graph = SwarmGraph::default();
        let tip = |graph: &SwarmGraph, key: &str| {
            build_swarm_hover_tooltip(
                graph, &HitTarget::Core(key.into()), None, Some(&snapshot), None,
                AccentPreset::default(), SwarmMode::Live, false, true,
            ).unwrap().subtitle
        };
        let key = "thisbe · alex";
        graph.ingest_event(&peer_dispatch("one", "Alex", Some((1, 2))), Some(&snapshot));
        let capacity = peer_capacity(&graph, key).unwrap();
        assert_eq!(capacity.nodes(), 1);
        assert_eq!(capacity.label(), "1 node · 2 models");
        assert!(tip(&graph, key).contains("1 node · 2 models"));
        graph.ingest_event(&peer_dispatch("two", "Robin", Some((2, 3))), None);
        assert!(tip(&graph, "thisbe · robin").contains("2 nodes · 3 models"));
        graph.ingest_event(&sample_dispatch("borrow", "Thisbe · Alex", "model", None, None), None);
        assert!(tip(&graph, "antigravity").contains("6 nodes online"));
        assert!(tip(&graph, key).contains("1 node · 2 models"));
    }

    #[test]
    fn same_named_peers_keep_distinct_counts_after_the_workspace_length_limit() {
        let mut graph = SwarmGraph::default();
        let name = "a".repeat(50);
        let other = format!("{name} (2)");
        graph.ingest_event(&peer_dispatch("one", &name, Some((1, 1))), None);
        graph.ingest_event(&peer_dispatch("two", &other, Some((1, 2))), None);
        assert_eq!(graph.active_cores().len(), 2);
        let label = |name: &str| peer_capacity(&graph, &format!("thisbe · {name}")).unwrap().label();
        assert_eq!(label(&name), "1 node · 1 model");
        assert_eq!(label(&other), "1 node · 2 models");
    }

    #[test]
    fn peer_counts_never_add_scopes_or_reuse_completed_access() {
        let mut graph = SwarmGraph::default();
        let label = |graph: &SwarmGraph| peer_capacity(graph, "thisbe · alex").unwrap().label();
        assert_eq!(label(&graph), "Thisbe peer");
        for id in ["one", "two"] {
            graph.ingest_event(&peer_dispatch(id, "Alex", Some((1, 2))), None);
        }
        assert_eq!(label(&graph), "1 node · 2 models");
        graph.ingest_event(&peer_dispatch("small", "Alex", Some((1, 1))), None);
        assert_eq!(label(&graph), "Thisbe peer");
        for id in ["one", "two"] {
            graph.runs.get_mut(id).unwrap().phase = SwarmPhase::Done;
        }
        assert_eq!(label(&graph), "1 node · 1 model");
        graph.ingest_event(&peer_dispatch("legacy", "Alex", None), None);
        assert_eq!(label(&graph), "Thisbe peer");
        graph.runs.get_mut("small").unwrap().phase = SwarmPhase::Done;
        assert_eq!(label(&graph), "Thisbe peer");
        graph.runs.get_mut("legacy").unwrap().phase = SwarmPhase::Error;
        assert_eq!(label(&graph), "Thisbe peer");
    }

    #[test]
    fn ingests_full_swarm_event_lifecycle_ok_and_error() {
        let mut state = SwarmCanvasState::default();

        state.live_graph.ingest_event(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: 100,
                orchestrator: "Claude Code".to_string(),
                goal: Some("Verify telemetry".to_string()),
                status: "active".to_string(),
                active_task: Some("swarm.rs".to_string()),
                detail: None,
                session_id: Some("sess-1".to_string()),
            },
            None,
        );
        assert_eq!(state.live_graph.orchestrator.name, "Claude Code");

        state
            .live_graph
            .ingest_event(&sample_dispatch("r1", "local", "ModelA", None, None), None);
        assert_eq!(state.live_graph.pods.len(), 1);
        assert_eq!(state.live_graph.runs["r1"].phase, SwarmPhase::Prompting);

        state.live_graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: 140,
                request_id: "r1".to_string(),
                correlation_id: None,
                node: "local".to_string(),
                model: "ModelA".to_string(),
                token_kind: SwarmTokenKind::Thinking,
                text: "analyzing edges...".to_string(),
                decode_tps: 64.0,
            },
            None,
        );
        assert_eq!(state.live_graph.runs["r1"].phase, SwarmPhase::Thinking);

        state.live_graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: 190,
                request_id: "r1".to_string(),
                correlation_id: None,
                node: "local".to_string(),
                model: "ModelA".to_string(),
                token_kind: SwarmTokenKind::Output,
                text: "fn ok() {}".to_string(),
                decode_tps: 112.5,
            },
            None,
        );
        assert_eq!(state.live_graph.runs["r1"].phase, SwarmPhase::Streaming);

        state.live_graph.ingest_event(
            &SwarmEvent::Complete {
                ts_ms: 400,
                request_id: "r1".to_string(),
                correlation_id: None,
                node: "local".to_string(),
                model: "ModelA".to_string(),
                ok: true,
                status_code: 200,
                latency_ms: 300.0,
                ttft_ms: Some(40.0),
                decode_tps: 112.5,
                prompt_tokens: 120,
                completion_tokens: 45,
                reasoning_tokens: 20,
                error: None,
                trace_id: Some("trace-r1".to_string()),
            },
            None,
        );
        assert_eq!(state.live_graph.runs["r1"].phase, SwarmPhase::Done);

        state
            .live_graph
            .ingest_event(&sample_dispatch("r2", "NYX", "ModelB", None, None), None);
        state.live_graph.ingest_event(
            &SwarmEvent::Complete {
                ts_ms: 500,
                request_id: "r2".to_string(),
                correlation_id: None,
                node: "NYX".to_string(),
                model: "ModelB".to_string(),
                ok: false,
                status_code: 503,
                latency_ms: 80.0,
                ttft_ms: None,
                decode_tps: 0.0,
                prompt_tokens: 50,
                completion_tokens: 0,
                reasoning_tokens: 0,
                error: Some("backend overloaded".to_string()),
                trace_id: None,
            },
            None,
        );
        assert_eq!(state.live_graph.runs["r2"].phase, SwarmPhase::Error);
        let agg = state.live_graph.aggregate_metrics();
        assert_eq!(agg.error_count, 1);
        assert_eq!(agg.completed_count, 1);
    }

    #[test]
    fn brand_inference_and_collision_free_distinct_colors_across_seven_endpoints() {
        let mut graph = SwarmGraph::default();
        let specs = [
            ("local", "Coder-32B", BackendKind::Unsloth, EndpointBrand::LocalGpu),
            ("NYX", "Reasoner-70B", BackendKind::Strata, EndpointBrand::LocalGpu),
            ("colab", "Draft-14B", BackendKind::Remote, EndpointBrand::CloudTunnel),
            ("kimi", "kimi-k2.5", BackendKind::Remote, EndpointBrand::Kimi),
            ("claude", "claude-sonnet-4", BackendKind::Remote, EndpointBrand::Anthropic),
            ("gemini", "gemini-2.5-pro", BackendKind::Remote, EndpointBrand::Gemini),
            ("copilot", "gpt-4o", BackendKind::Remote, EndpointBrand::Copilot),
        ];

        let mut assigned_hexes: HashSet<u32> = HashSet::new();
        for (idx, &(node, model, backend, expected_brand)) in specs.iter().enumerate() {
            let inferred = infer_endpoint_brand(node, model, backend, None, None);
            assert_eq!(inferred, expected_brand, "brand mismatch for {node}/{model}");

            let mut ev = sample_dispatch(&format!("b-{idx}"), node, model, None, None);
            if let SwarmEvent::Dispatch {
                backend: ref mut b, ..
            } = ev
            {
                *b = backend;
            }
            graph.ingest_event(&ev, None);
            let pod = &graph.pods[&pod_key_for_core("antigravity", node, model)];
            assert_eq!(pod.brand, expected_brand);
            assert!(
                assigned_hexes.insert(pod.color.to_hex()),
                "collision detected: {node} reused color #{:06X}",
                pod.color.to_hex()
            );
        }
        assert_eq!(assigned_hexes.len(), specs.len());
    }

    #[test]
    fn replay_schedule_compresses_idle_gaps_and_isolates_replay_from_live() {
        let base = 1_700_000_000_000_i64;
        let spans = vec![
            LlmSpanSummary {
                span_id: "s1".to_string(),
                trace_id: "t1".to_string(),
                started_at_ms: base,
                ended_at_ms: base + 2000,
                latency_ms: 2000.0,
                decode_tps: Some(90.0),
                node: "local".to_string(),
                provider: "unsloth".to_string(),
                model: "Coder-32B".to_string(),
                status_ok: true,
                input_preview: "first burst".to_string(),
                output_preview: "first out".to_string(),
                ..Default::default()
            },
            // 2-hour silent gap (7_200_000 ms) must collapse to 0.5s compressed!
            LlmSpanSummary {
                span_id: "s2".to_string(),
                trace_id: "t2".to_string(),
                started_at_ms: base + 7_200_000,
                ended_at_ms: base + 7_202_000,
                latency_ms: 2000.0,
                decode_tps: Some(120.0),
                node: "kimi".to_string(),
                provider: "remote".to_string(),
                model: "kimi-k2.5".to_string(),
                status_ok: true,
                input_preview: "second burst".to_string(),
                output_preview: "second out".to_string(),
                ..Default::default()
            },
        ];

        let sched = ReplaySchedule::build(&spans);
        assert_eq!(sched.items.len(), 2);
        let gap_comp = sched.items[1].comp_start_s - sched.items[0].comp_end_s;
        assert!(
            (0.40..=0.65).contains(&gap_comp),
            "expected ~0.5s compressed gap, got {gap_comp}"
        );
        assert!(sched.total_compressed_s < 10.0);

        // Playing replay populates replay_graph while leaving live_graph completely untouched!
        let mut state = SwarmCanvasState::default();
        state
            .live_graph
            .ingest_event(&sample_dispatch("live-only", "NYX", "ModelLive", None, None), None);
        let live = LiveDataState {
            swarm_replay_spans: spans,
            swarm_replay_gen: 1,
            ..Default::default()
        };
        state.enter_replay_mode_for_demo(&live);
        assert_eq!(state.mode, SwarmMode::Replay);
        assert!(!state.replay_graph.pods.is_empty());
        assert_eq!(state.live_graph.pods.len(), 1);
        assert!(state.live_graph.runs.contains_key("live-only"));
        assert!(!state.live_graph.runs.contains_key("s1"));
    }

    #[test]
    fn tool_and_verify_sparks_spawn_hit_test_and_expire_with_hover_pause() {
        let mut state = SwarmCanvasState::default();
        state.live_graph.ingest_event(
            &sample_dispatch("r1", "local", "Coder-32B", None, None),
            None,
        );
        // Tool pulse -> Core spark
        state.live_graph.ingest_event(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: 1000,
                orchestrator: "Antigravity".to_string(),
                goal: None,
                status: "active".to_string(),
                active_task: Some("edit_file swarm.rs".to_string()),
                detail: Some("Updating sparks".to_string()),
                session_id: None,
            },
            None,
        );
        // Verify PASS pulse -> anchored to local Pod
        state.live_graph.ingest_event(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: 1100,
                orchestrator: "Antigravity".to_string(),
                goal: None,
                status: "active".to_string(),
                active_task: Some("cargo test".to_string()),
                detail: Some("Attempt 1 PASSED on local".to_string()),
                session_id: None,
            },
            None,
        );
        assert_eq!(state.live_graph.sparks.len(), 2);
        assert!(
            state
                .live_graph
                .sparks
                .values()
                .any(|s| matches!(s.anchor, SparkAnchor::Core(_)) && s.kind == SparkKind::Write)
        );
        assert!(
            state
                .live_graph
                .sparks
                .values()
                .any(|s| matches!(s.anchor, SparkAnchor::Pod(_)) && s.kind == SparkKind::VerifyPass)
        );
        state.live_graph.solve_layout_immediate(None);
        assert!(
            !state.live_graph.flint_particles.is_empty(),
            "spawning command/verify sparks must ignite flint-and-steel ember particles"
        );
        assert!(
            !state.live_graph.flint_flashes.is_empty(),
            "spawning sparks must create a rim strike flash"
        );

        for sp in state.live_graph.sparks.values_mut() {
            sp.spawn_t = 1.0;
        }
        state.live_graph.solve_layout_immediate(None);

        // Hit-test spark directly
        let vp = vec2(640.0, 400.0);
        let wires = state.live_graph.build_wire_geometries(
            state.camera,
            vp,
            &state.selection,
            &state.hovered,
            None,
            None,
        );
        let first_spark = state.live_graph.ordered_sparks()[0].clone();
        let sp_screen = state.camera.world_to_screen(first_spark.pos, vp);
        assert_eq!(
            state.live_graph.hit_test(state.camera, sp_screen, vp, &wires),
            HitTarget::Spark(first_spark.id.clone())
        );

        // Hovering pauses 4s spark cooldown; unhovering expires after 4s max
        state.hovered = HitTarget::Spark(first_spark.id.clone());
        for _ in 0..100 {
            state.tick(0.05, None);
        }
        assert!(
            state.live_graph.sparks.contains_key(&first_spark.id),
            "hovered spark must not expire"
        );
        state.hovered = HitTarget::Background;
        for _ in 0..86 {
            state.tick(0.05, None);
        }
        assert!(
            !state.live_graph.sparks.contains_key(&first_spark.id),
            "unhovered spark should expire within 4.0s max"
        );
    }

    #[test]
    fn zero_overlaps_across_pods_petals_sparks_and_mid_wire_pills() {
        let mut state = SwarmCanvasState::default();
        state.seed_demo_burst();

        let vp = vec2(640.0, 400.0);
        state.camera.zoom = 0.85;
        let wires = state.live_graph.build_wire_geometries(
            state.camera,
            vp,
            &state.selection,
            &state.hovered,
            None,
            None,
        );

        let core_r = Rect::from_center_size(Vec2::ZERO, CORE_SIZE);
        let mut solid_rects: Vec<(String, Rect)> = vec![("core".to_string(), core_r)];
        for pod in state.live_graph.pods.values() {
            solid_rects.push((format!("pod:{}", pod.id), Rect::from_center_size(pod.pos, POD_SIZE)));
        }
        for pt in state.live_graph.petals.values() {
            solid_rects.push((
                format!("petal:{}", pt.request_id),
                Rect::from_center_size(pt.pos, PETAL_SIZE),
            ));
        }
        for sp in state.live_graph.sparks.values() {
            solid_rects.push((
                format!("spark:{}", sp.id),
                Rect::from_center_size(sp.pos, SPARK_SIZE),
            ));
        }

        // Zero pairwise intersections among Core, Pods, Petals, and Sparks!
        for i in 0..solid_rects.len() {
            for j in (i + 1)..solid_rects.len() {
                assert!(
                    !solid_rects[i].1.intersects(&solid_rects[j].1),
                    "overlap between {} and {}",
                    solid_rects[i].0,
                    solid_rects[j].0
                );
            }
        }

        // Every placed mid-wire pill has zero overlap with any node or spark!
        let screen_solids: Vec<Rect> = solid_rects
            .iter()
            .map(|(_, r)| state.camera.world_rect_to_screen(r.center(), r.size(), vp))
            .collect();
        for w in &wires {
            if w.pill_rect.is_positive() {
                for sr in &screen_solids {
                    assert!(
                        !w.pill_rect.intersects(sr),
                        "wire pill {} intersects node/spark rect",
                        w.request_id
                    );
                }
            }
        }
    }

    #[test]
    fn effective_tps_particle_speed_strictly_increases_across_all_active_phases() {
        for phase in [SwarmPhase::Thinking, SwarmPhase::Streaming, SwarmPhase::ToolCalling] {
            let (_, s20, _, _) = tps_particle_kinematics(phase, 20.0);
            let (_, s50, _, _) = tps_particle_kinematics(phase, 50.0);
            let (_, s100, _, _) = tps_particle_kinematics(phase, 100.0);
            let (_, s180, _, _) = tps_particle_kinematics(phase, 180.0);
            assert!(s20 < s50 && s50 < s100 && s100 < s180);
            assert!(s180 <= 4.61 && s20 >= 1.2);
        }
    }

    #[test]
    fn native_siblings_wire_to_the_core_and_only_real_children_branch_off() {
        let mut graph = SwarmGraph::default();
        for (id, parent) in [("alpha", None), ("beta", None), ("gamma", None), ("child", Some("beta"))] {
            let mut event = sample_dispatch(id, "openai", "same", parent, Some("default"));
            if let SwarmEvent::Dispatch { task_type, orchestrator, .. } = &mut event {
                *task_type = Some("subagent".into());
                *orchestrator = "Codex · site".into();
            }
            graph.ingest_event(&event, None);
            graph.ingest_event(&event, None);
        }
        assert_eq!(graph.pods.len(), 3);
        assert_eq!(graph.petals.len(), 1);
        for id in ["alpha", "beta", "gamma"] {
            let (from, size, _, _, nested) = graph.wire_endpoints_world(id).unwrap();
            assert_eq!(from, graph.core_pos_for_orchestrator("Codex · site"));
            assert_eq!(size, CORE_SIZE);
            assert!(!nested);
            assert_eq!(graph.pods[&graph.runs[id].endpoint_id].primary_run_id, id);
        }
        let beta = &graph.runs["beta"].endpoint_id;
        assert_eq!(graph.petals["child"].parent, PetalParent::Pod(beta.clone()));
        graph.ingest_event(&SwarmEvent::Token {
            ts_ms: 1_700_000_000_010, request_id:"gamma".into(), correlation_id:None,
            node:"openai".into(), model:"same".into(), token_kind:SwarmTokenKind::ToolCall,
            text:"read_file(src/main.rs)".into(), decode_tps:0.0,
        }, None);
        let owner = SparkAnchor::Pod(graph.runs["gamma"].endpoint_id.clone());
        assert!(graph.sparks.values().any(|s| s.anchor == owner));
    }

    #[test]
    fn a_resumed_native_worker_reappears_and_stale_completion_cannot_close_it() {
        let mut graph = SwarmGraph::default();
        let mut worker = sample_dispatch("worker", "openai", "same", None, Some("default"));
        if let SwarmEvent::Dispatch { task_type, .. } = &mut worker {
            *task_type = Some("subagent".into());
        }
        graph.ingest_event(&worker, None);
        let end = SwarmEvent::Complete {
            ts_ms: 1_700_000_000_050, request_id:"worker".into(), correlation_id:None,
            node:"openai".into(), model:"same".into(), ok:true, status_code:200,
            latency_ms:50., ttft_ms:None, decode_tps:0., prompt_tokens:0, completion_tokens:0,
            reasoning_tokens:0, error:None, trace_id:None,
        };
        graph.ingest_event(&end, None);
        for frame in 1..120 {
            graph.tick(0.05, frame as f32 * 0.05, 1.0, None, &HitTarget::Background, &mut None, &mut None);
        }
        assert!(graph.pods.is_empty());
        graph.ingest_event(&worker, None);
        assert!(graph.pods.is_empty());
        if let SwarmEvent::Dispatch { ts_ms, .. } = &mut worker { *ts_ms += 100; }
        graph.ingest_event(&worker, None);
        graph.ingest_event(&end, None);
        assert_eq!(graph.runs["worker"].phase, SwarmPhase::Prompting);
        assert_eq!(graph.pods.len(), 1);
    }

    #[test]
    fn four_concurrent_calls_on_same_endpoint_spawn_one_pod_and_three_petals_even_after_first_finishes() {
        let mut state = SwarmCanvasState::default();
        for i in 1..=4 {
            state.live_graph.ingest_event(
                &sample_dispatch(
                    &format!("ornith-{i}"),
                    "local",
                    "Ornith-35B",
                    None,
                    Some(&format!("thread-{i}")),
                ),
                None,
            );
        }
        assert_eq!(state.live_graph.pods.len(), 1);
        assert_eq!(state.live_graph.petals.len(), 3);

        state.live_graph.ingest_event(
            &SwarmEvent::Complete {
                ts_ms: 999,
                request_id: "ornith-1".to_string(),
                correlation_id: None,
                node: "local".to_string(),
                model: "Ornith-35B".to_string(),
                ok: true,
                status_code: 200,
                latency_ms: 400.0,
                ttft_ms: Some(40.0),
                decode_tps: 110.0,
                prompt_tokens: 100,
                completion_tokens: 60,
                reasoning_tokens: 0,
                error: None,
                trace_id: None,
            },
            None,
        );
        state.live_graph.ingest_event(
            &sample_dispatch("ornith-5", "local", "Ornith-35B", None, Some("thread-5")),
            None,
        );
        assert_eq!(state.live_graph.pods.len(), 1);
        assert_eq!(state.live_graph.petals.len(), 4);
    }

    #[test]
    fn renders_live_replay_and_all_five_inspectors_without_panic() {
        let mut ctx = Context::new();
        let brands = BrandTextureAtlas::load(&mut ctx);
        let mut state = SwarmCanvasState::default();
        let live = LiveDataState::default();
        let area = rect(18.0, 76.0, 1244.0, 712.0);
        let mat = Material::THICK;

        // Live demo burst across all 5 inspector modes (Core, Wire, Pod, Petal, Spark)
        state.seed_demo_burst();
        let first_petal = state.live_graph.ordered_petals()[0].request_id.clone();
        let first_spark = state.live_graph.ordered_sparks()[0].id.clone();
        for i in 0..5 {
            match i {
                0 => state.select_core(),
                1 => state.select_first_wire(),
                2 => state.select_first_pod(),
                3 => state.selection = Some(SwarmSelection::Petal(first_petal.clone())),
                _ => state.selection = Some(SwarmSelection::Spark(first_spark.clone())),
            }
            ctx.begin_frame(vec2(1280.0, 800.0), 1.0, i as f64 / 30.0, &[]);
            let act = show_swarm_fullscreen(
                &mut ctx,
                area,
                mat,
                AccentPreset::ProMonochrome,
                &brands,
                &mut state,
                &live,
            );
            ctx.end_frame();
            assert_eq!(act, SwarmAction::None);
        }

        // Replay mode with Quick-Timelapse Scrubber
        state.enter_replay_mode_for_demo(&live);
        ctx.begin_frame(vec2(1280.0, 800.0), 1.0, 0.5, &[]);
        let act = show_swarm_fullscreen(
            &mut ctx,
            area,
            mat,
            AccentPreset::AppleBlue,
            &brands,
            &mut state,
            &live,
        );
        ctx.end_frame();
        assert_eq!(act, SwarmAction::None);
    }

    #[test]
    fn true_to_life_nodes_and_secondary_cores_exit_smoothly_and_auto_fit_defaults_on() {
        let mut state = SwarmCanvasState::default();
        assert!(state.auto_fit, "auto_fit should default to true");

        state
            .live_graph
            .ingest_event(&sample_dispatch("flow-1", "local", "ModelF", None, None), None);
        state.live_graph.ingest_event(
            &SwarmEvent::Complete {
                ts_ms: 200,
                request_id: "flow-1".to_string(),
                correlation_id: None,
                node: "local".to_string(),
                model: "ModelF".to_string(),
                ok: true,
                status_code: 200,
                latency_ms: 140.0,
                ttft_ms: Some(30.0),
                decode_tps: 95.0,
                prompt_tokens: 20,
                completion_tokens: 30,
                reasoning_tokens: 0,
                error: None,
                trace_id: None,
            },
            None,
        );
        let ep_id = pod_key_for_core("antigravity", "local", "ModelF");

        // Advance 1.1s -> inside true-to-life exit fade window (0.45s..1.80s)
        for _ in 0..22 {
            state.tick(0.05, None);
        }
        assert!(state.live_graph.pods.contains_key(&ep_id));
        let mid_fade = state.live_graph.pods[&ep_id].fade_t;
        assert!(
            mid_fade > 0.25 && mid_fade < 0.75,
            "expected smooth mid-exit fade, got {mid_fade}"
        );

        // Hover pauses exit and restores full opacity
        state.hovered = HitTarget::Pod(ep_id.clone());
        for _ in 0..30 {
            state.tick(0.05, None);
        }
        assert!(state.live_graph.pods.contains_key(&ep_id));
        assert!((state.live_graph.pods[&ep_id].fade_t - 1.0).abs() < 1e-3);

        // Unhover -> finishes remaining ~0.7s and exits cleanly
        state.hovered = HitTarget::Background;
        for _ in 0..20 {
            state.tick(0.05, None);
        }
        assert!(!state.live_graph.pods.contains_key(&ep_id));

        // Secondary idle Project Core fades out smoothly over 4.0s while keeping primary Core alive
        state.live_graph.ingest_event(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: 1000,
                orchestrator: "Antigravity · Local-AI-Dash".to_string(),
                goal: None,
                status: "active".to_string(),
                active_task: Some("Working".to_string()),
                detail: None,
                session_id: Some("s1".to_string()),
            },
            None,
        );
        state.live_graph.ingest_event(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: 1050,
                orchestrator: "Antigravity · FuzzerLLM".to_string(),
                goal: None,
                status: "idle".to_string(),
                active_task: None,
                detail: None,
                session_id: Some("s2".to_string()),
            },
            None,
        );
        assert_eq!(state.live_graph.orchestrators.len(), 2);
        // Advance 3.3s -> FuzzerLLM Core should be fading smoothly
        for _ in 0..66 {
            state.tick(0.05, None);
        }
        let fuzz_key = SwarmGraph::normalize_orch_key("Antigravity · FuzzerLLM");
        let fuzz_fade = state
            .live_graph
            .core_fade
            .get(&fuzz_key)
            .copied()
            .unwrap_or(1.0);
        assert!(
            fuzz_fade < 0.7,
            "expected idle secondary Core to fade smoothly, got {fuzz_fade}"
        );
        // Advance another 1.0s -> FuzzerLLM Core exits cleanly, primary Core stays!
        for _ in 0..20 {
            state.tick(0.05, None);
        }
        assert_eq!(state.live_graph.orchestrators.len(), 1);
        assert!(
            state
                .live_graph
                .orchestrators
                .contains_key(&SwarmGraph::normalize_orch_key(
                    "Antigravity · Local-AI-Dash"
                ))
        );
    }

    #[test]
    fn short_agent_badge_extracts_meaningful_tail_from_delimited_names() {
        assert_eq!(short_agent_badge("local-coder:code:app.py", 14), "app.py");
        assert_eq!(
            short_agent_badge("local-coder:fix:src/cli/monitor_cmd.py", 14),
            "monitor_cmd.py"
        );
        assert_eq!(short_agent_badge("lead-coder", 14), "lead-coder");
        let long = short_agent_badge("local-coder:code:test_crash_clusterer.py", 14);
        assert!(long.starts_with("test_crash_c"), "got {long}");
    }

    #[test]
    fn tps_sparkline_samples_fleet_and_pods_and_bounds_history() {
        let mut state = SwarmCanvasState::default();
        state
            .live_graph
            .ingest_event(&sample_dispatch("sp-1", "colab", "Qwen3.8-27B", None, None), None);
        state.live_graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: 150,
                request_id: "sp-1".to_string(),
                correlation_id: None,
                node: "colab".to_string(),
                model: "Qwen3.8-27B".to_string(),
                token_kind: SwarmTokenKind::Output,
                text: "def fast(): pass".to_string(),
                decode_tps: 128.0,
            },
            None,
        );

        // Tick across >20s (50 steps of 0.5s) -> history must populate and remain capped at TPS_SPARKLINE_CAP.
        for _ in 0..50 {
            state.tick(0.5, None);
        }
        let ep_id = pod_key_for_core("antigravity", "colab", "Qwen3.8-27B");
        let pod_hist = &state.live_graph.pods[&ep_id].tps_history;
        assert!(pod_hist.len() >= 10 && pod_hist.len() <= TPS_SPARKLINE_CAP);
        assert!(pod_hist.back().copied().unwrap_or(0.0) > 100.0);
        assert!(
            state.live_graph.fleet_tps_history.len() >= 10
                && state.live_graph.fleet_tps_history.len() <= TPS_SPARKLINE_CAP
        );

        state.live_graph.clear();
        assert!(state.live_graph.fleet_tps_history.is_empty());
    }

    #[test]
    fn fleet_dock_collects_active_and_standby_nodes_with_consistent_colors() {
        let mut state = SwarmCanvasState::default();
        state.seed_demo_burst();
        let entries = collect_fleet_dock_entries(&state.live_graph, None, None);
        assert_eq!(entries.len(), 4, "demo burst has 4 distinct endpoint nodes");
        // Active streaming endpoints sort ahead of terminal/standby nodes by live TPS desc
        assert!(entries[0].active_threads > 0);
        assert!(entries[0].live_tps >= entries[1].live_tps);
        for e in &entries {
            assert!(e.primary_pod_id.is_some());
            let pod = &state.live_graph.pods[e.primary_pod_id.as_ref().unwrap()];
            assert_eq!(
                e.color.to_hex(),
                pod.color.to_hex(),
                "dock chip color for {} must match endpoint pod color",
                e.display_name
            );
        }
    }

    #[test]
    fn hover_tooltip_builds_rich_summaries_for_spark_petal_wire_and_dock() {
        let mut state = SwarmCanvasState::default();
        state.seed_demo_burst();

        // 1. Spark tooltip
        let spark_id = state.live_graph.sparks.keys().next().unwrap().clone();
        let spark_tip = build_swarm_hover_tooltip(
            &state.live_graph,
            &HitTarget::Spark(spark_id.clone()),
            None,
            None,
            None,
            AccentPreset::AppleBlue,
            SwarmMode::Live,
            false,
            true,
        )
        .expect("spark tooltip should build");
        assert!(!spark_tip.title.is_empty());
        assert!(spark_tip.detail.is_some());
        // Suppressed when already selected in Inspector
        assert!(
            build_swarm_hover_tooltip(
                &state.live_graph,
                &HitTarget::Spark(spark_id.clone()),
                Some(&SwarmSelection::Spark(spark_id)),
                None,
                None,
                AccentPreset::AppleBlue,
                SwarmMode::Live,
                false,
                true,
            )
            .is_none()
        );

        // 2. Petal tooltip
        let petal_id = state.live_graph.petals.keys().next().unwrap().clone();
        let petal_tip = build_swarm_hover_tooltip(
            &state.live_graph,
            &HitTarget::Petal(petal_id.clone()),
            None,
            None,
            None,
            AccentPreset::AppleBlue,
            SwarmMode::Live,
            false,
            true,
        )
        .expect("petal tooltip should build");
        assert!(!petal_tip.subtitle.is_empty());

        // 3. Wire tooltip
        let wire_tip = build_swarm_hover_tooltip(
            &state.live_graph,
            &HitTarget::Wire(petal_id),
            None,
            None,
            None,
            AccentPreset::AppleBlue,
            SwarmMode::Live,
            false,
            true,
        )
        .expect("wire tooltip should build");
        assert_eq!(wire_tip.tag, "ROUTE");

        // 4. Fleet Dock chip tooltip
        let dock_entries = collect_fleet_dock_entries(&state.live_graph, None, None);
        let dock_tip = build_swarm_hover_tooltip(
            &state.live_graph,
            &HitTarget::Background,
            None,
            None,
            dock_entries.first(),
            AccentPreset::AppleBlue,
            SwarmMode::Live,
            false,
            true,
        )
        .expect("dock tooltip should build");
        assert_eq!(dock_tip.tag, "LIVE NODE");
        assert_eq!(dock_tip.hint, Some("Click to focus pod"));
    }

    #[test]
    fn ring1_angle_never_flips_existing_pod_across_core_on_growth() {
        let angles: Vec<f32> = (1..=4).map(|n| ring1_angle(0, n)).collect();
        for (i, &a) in angles.iter().enumerate() {
            assert!(
                a.cos() > 0.5,
                "pod 0 at count={} should stay in right half-plane, got rad={a}",
                i + 1
            );
        }
        for w in angles.windows(2) {
            let delta = (w[1] - w[0]).abs();
            assert!(
                delta < 0.8,
                "pod 0 moved too far ({delta:.2} rad) across growth step"
            );
        }
        // Pod 1 stays on the left half-plane from count=2 -> count=3
        assert!(ring1_angle(1, 2).cos() < -0.5);
        assert!(ring1_angle(1, 3).cos() < -0.5);
    }

    #[test]
    fn orchestrator_status_and_core_pulse_reflect_real_lifecycle_events() {
        assert_eq!(
            orchestrator_status_presentation("verifying", 0, SwarmMode::Live, false),
            ("VERIFYING", SEMANTIC_TEAL, true)
        );
        assert_eq!(
            orchestrator_status_presentation("planning", 0, SwarmMode::Live, false),
            ("PLANNING", SEMANTIC_PURPLE, true)
        );
        assert_eq!(
            orchestrator_status_presentation("triage", 0, SwarmMode::Live, false),
            ("TRIAGE", SEMANTIC_AMBER, true)
        );
        assert_eq!(
            orchestrator_status_presentation("waiting", 0, SwarmMode::Live, false),
            ("NEEDS YOU", SEMANTIC_AMBER, true)
        );
        assert_eq!(
            orchestrator_status_presentation("error", 0, SwarmMode::Live, false),
            ("ERROR", DOT_BAD, true)
        );
        assert_eq!(
            orchestrator_status_presentation("idle", 0, SwarmMode::Live, false),
            ("IDLE", DOT_IDLE, false)
        );
        assert_eq!(
            orchestrator_status_presentation("idle", 2, SwarmMode::Live, false),
            ("ORCHESTRATING", DOT_OK, true)
        );

        let mut state = SwarmCanvasState::default();
        assert!(state.live_graph.core_pulses.is_empty());
        state.live_graph.ingest_event(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: 100,
                orchestrator: "Antigravity".to_string(),
                goal: Some("Verify tests".to_string()),
                status: "verifying".to_string(),
                active_task: Some("pytest".to_string()),
                detail: None,
                session_id: None,
            },
            None,
        );
        assert!(state.live_graph.core_pulses.contains_key("antigravity"));
        for _ in 0..20 {
            state.tick(0.05, None);
        }
        assert!(
            state.live_graph.core_pulses.is_empty(),
            "core pulse shockwave should decay cleanly after 0.68s"
        );

        // Stale active orchestrator status auto-decays back to idle after 90s with 0 active runs
        for _ in 0..95 {
            state.tick(1.0, None);
        }
        assert_eq!(state.live_graph.orchestrator.status, "idle");
        assert!(state.live_graph.orchestrator.active_task.is_none());
    }

    #[test]
    fn keyboard_cycle_selection_and_copy_payload_cover_all_inspector_views() {
        let mut state = SwarmCanvasState::default();
        state.seed_demo_burst();

        // Tab cycles Core -> Pod 0 -> Pod 1 -> ... -> wraps cleanly
        let first = cycle_swarm_selection(&state.live_graph, None, false);
        assert!(matches!(first, Some(SwarmSelection::Core(_))));
        let second = cycle_swarm_selection(&state.live_graph, first.as_ref(), false);
        assert!(matches!(second, Some(SwarmSelection::Pod(_))));
        let back = cycle_swarm_selection(&state.live_graph, second.as_ref(), true);
        assert_eq!(back, first);

        // Copy respects the selected inspector tab.
        let run = state
            .live_graph
            .runs
            .values()
            .find(|r| !r.thinking_buf.is_empty() && !r.output_buf.is_empty())
            .expect("demo burst has a run with both thinking and output");
        let prompt = endpoint_inspector_copy_text(run, InspectorStreamFilter::Prompt).unwrap();
        assert_eq!(prompt, run.prompt_preview.trim());
        let th = endpoint_inspector_copy_text(run, InspectorStreamFilter::Thinking).unwrap();
        let out = endpoint_inspector_copy_text(run, InspectorStreamFilter::Output).unwrap();
        let split = endpoint_inspector_copy_text(run, InspectorStreamFilter::Split).unwrap();
        assert!(split.contains("<think>") && split.contains(&th) && split.contains(&out));
    }

    #[test]
    fn extract_rolling_lines_wraps_on_word_boundaries_without_splitting_short_words() {
        let lines = extract_rolling_lines("All 32 unit tests passed in 0.03s.", 2, 24, true);
        assert_eq!(lines, vec!["All 32 unit tests passed", "in 0.03s."]);

        // Prompting head mode shows opening words cleanly instead of chopping tail fragments
        let head = extract_rolling_lines(
            "Summarize latency metrics across all endpoints and highlight any prompt anomalies.",
            2,
            26,
            false,
        );
        assert_eq!(
            head,
            vec!["Summarize latency metrics", "across all endpoints and"]
        );
    }

    #[test]
    fn replay_schedule_marks_error_ticks_and_finds_nearest_span_at_scrub() {
        let ok_span = LlmSpanSummary {
            span_id: "s-ok".to_string(),
            trace_id: "t-1".to_string(),
            started_at_ms: 1_700_000_000_000,
            ended_at_ms: 1_700_000_002_000,
            latency_ms: 2000.0,
            node: "colab".to_string(),
            model: "Qwen3.8".to_string(),
            status_ok: true,
            status_code: Some(200),
            decode_tps: Some(115.0),
            completion_tokens: 230,
            ..Default::default()
        };
        let err_span = LlmSpanSummary {
            span_id: "s-err".to_string(),
            trace_id: "t-2".to_string(),
            started_at_ms: 1_700_000_060_000,
            ended_at_ms: 1_700_000_061_000,
            latency_ms: 1000.0,
            node: "NYX".to_string(),
            model: "gemma-4".to_string(),
            status_ok: false,
            status_code: Some(502),
            ..Default::default()
        };
        let sched = ReplaySchedule::build(&[ok_span, err_span]);
        assert_eq!(sched.density_ticks.len(), 2);
        assert!(!sched.density_ticks[0].is_error, "first span should be OK tick");
        assert!(sched.density_ticks[1].is_error, "second span should be flagged error tick");

        let near_start = sched.nearest_item_at(sched.items[0].comp_start_s + 0.1).unwrap();
        assert_eq!(near_start.span.span_id, "s-ok");
        let near_err = sched.nearest_item_at(sched.items[1].comp_start_s + 0.1).unwrap();
        assert_eq!(near_err.span.span_id, "s-err");

        // Large overnight runs (>64 spans) downsample into <=96 histogram buckets preserving errors.
        let mut many = Vec::new();
        for i in 0..300i64 {
            many.push(LlmSpanSummary {
                span_id: format!("bulk-{i}"),
                trace_id: format!("tr-{i}"),
                started_at_ms: 1_700_000_000_000 + i * 5000,
                ended_at_ms: 1_700_000_000_000 + i * 5000 + 800,
                latency_ms: 800.0,
                node: "local".to_string(),
                model: "Ornith".to_string(),
                status_ok: i != 150,
                status_code: Some(if i == 150 { 502 } else { 200 }),
                ..Default::default()
            });
        }
        let big = ReplaySchedule::build(&many);
        assert!(big.density_ticks.len() <= 96 && big.density_ticks.len() >= 10);
        assert!(big.density_ticks.iter().any(|t| t.is_error));
        assert_eq!(big.error_count(), 1);
        let first_err = big.next_error_after(0.0).expect("should find error at idx 150");
        assert_eq!(first_err.span.span_id, "bulk-150");
        let wrapped = big
            .next_error_after(first_err.comp_end_s + 1.0)
            .expect("should wrap back to first error");
        assert_eq!(wrapped.span.span_id, "bulk-150");
    }

    #[test]
    fn core_title_splits_compound_orchestrator_names_and_builds_core_tooltip_and_wire_link() {
        assert_eq!(
            format_core_orchestrator_title("Antigravity · fleet"),
            ("Antigravity".to_string(), Some("fleet".to_string()))
        );
        assert_eq!(
            format_core_orchestrator_title("Antigravity"),
            ("Antigravity".to_string(), None)
        );
        assert_eq!(
            format_core_orchestrator_title("   "),
            ("Orchestrator".to_string(), None)
        );

        let mut state = SwarmCanvasState::default();
        state.live_graph.orchestrator.name = "Antigravity · fleet".to_string();
        let fleet_key = SwarmGraph::normalize_orch_key("Antigravity · fleet");
        let tip = build_swarm_hover_tooltip(
            &state.live_graph,
            &HitTarget::Core(fleet_key),
            None,
            None,
            None,
            AccentPreset::default(),
            SwarmMode::Live,
            false,
            true,
        )
        .expect("hovering unselected Core should build a tooltip");
        assert_eq!(tip.tag, "IDLE");
        assert_eq!(tip.title, "Antigravity · fleet");
        assert_eq!(
            tip.hint,
            Some("Click for fleet stats & 6H replay · Drag to move")
        );

        // Hovering a Fleet Dock chip cross-highlights the connecting Core -> Pod wire too
        state.seed_demo_burst();
        let wires = state.live_graph.build_wire_geometries(
            SwarmCamera::default(),
            vec2(640.0, 400.0),
            &None,
            &HitTarget::Background,
            Some("gpu-rig"),
            None,
        );
        let rig_wire = wires
            .iter()
            .find(|w| !w.is_ring2 && w.request_id.contains("gpu-rig"))
            .expect("demo burst has gpu-rig Ring-1 wire");
        assert!(rig_wire.is_hovered, "dock hover should illuminate connecting wire");
        let local_wire = wires
            .iter()
            .find(|w| !w.is_ring2 && w.request_id.contains("local"))
            .expect("demo burst has local Ring-1 wire");
        assert!(!local_wire.is_hovered, "unrelated wires should stay unhovered");

        // Multi-core topology: 2 simultaneous project Cores + Shared Pod dual wires + anchored Core sparks!
        state.seed_multicore_demo();
        let cores = state.live_graph.active_cores();
        assert_eq!(cores.len(), 2, "must create 2 independent Project Cores");
        assert!((cores[0].1.x - cores[1].1.x).abs() >= 400.0);
        assert!(
            !state.live_graph.petals.is_empty(),
            "chained Kimi -> Gemini child petal must exist"
        );
    }

    #[test]
    fn multicore_draggable_cores_shared_pod_dual_wires_and_anchored_flint_sparks() {
        let mut state = SwarmCanvasState::default();
        state.seed_multicore_demo();
        let cores = state.live_graph.active_cores();
        assert_eq!(cores.len(), 2);

        let (k0, p0, st0) = &cores[0];
        let (k1, p1, st1) = &cores[1];
        assert_ne!(k0, k1);

        // Distinct project rim hues for same-harness sibling projects
        let c0 = state.live_graph.core_rim_color(k0, &cores);
        let c1 = state.live_graph.core_rim_color(k1, &cores);
        assert_ne!(
            c0.to_hex(),
            c1.to_hex(),
            "same-harness sibling projects must get distinct rim colors"
        );

        // Local-AI-Dash merged 2 concurrent chats into 1 Core
        let dash_core = [st0, st1]
            .into_iter()
            .find(|s| s.name.contains("Local-AI-Dash"))
            .expect("Local-AI-Dash core present");
        assert_eq!(dash_core.active_sessions.len(), 2);

        // Clicking Core 0 vs Core 1 hit-tests distinct Core keys!
        let vp = vec2(640.0, 400.0);
        let wires = state.live_graph.build_wire_geometries(
            state.camera,
            vp,
            &state.selection,
            &state.hovered,
            None,
            None,
        );
        let s0 = state.camera.world_to_screen(*p0, vp);
        let s1 = state.camera.world_to_screen(*p1, vp);
        assert_eq!(
            state.live_graph.hit_test(state.camera, s0, vp, &wires),
            HitTarget::Core(k0.clone())
        );
        assert_eq!(
            state.live_graph.hit_test(state.camera, s1, vp, &wires),
            HitTarget::Core(k1.clone())
        );

        // Strict per-orchestrator Pod isolation: each Project Core owns its own dedicated Pod
        // for `local::Qwen3-Coder-32B` with zero cross-wiring between Cores.
        let dash_key = [k0.clone(), k1.clone()]
            .into_iter()
            .find(|k| k.contains("local-ai-dash"))
            .expect("Local-AI-Dash core key");
        let fuzzer_key = [k0.clone(), k1.clone()]
            .into_iter()
            .find(|k| k.contains("fuzzerllm"))
            .expect("FuzzerLLM core key");
        let dash_ep = pod_key_for_core(&dash_key, "local", "Qwen3-Coder-32B");
        let fuzzer_ep = pod_key_for_core(&fuzzer_key, "local", "Qwen3-Coder-32B");
        assert_ne!(dash_ep, fuzzer_ep, "each orchestrator must have its own isolated Pod key");
        let dash_pod = state.live_graph.pods.get(&dash_ep).expect("Local-AI-Dash local pod");
        let fuzzer_pod = state.live_graph.pods.get(&fuzzer_ep).expect("FuzzerLLM local pod");
        let dash_owners = state.live_graph.pod_owning_cores(dash_pod, &cores);
        let fuzzer_owners = state.live_graph.pod_owning_cores(fuzzer_pod, &cores);
        assert_eq!(dash_owners.len(), 1);
        assert_eq!(dash_owners[0].0, dash_key);
        assert_eq!(fuzzer_owners.len(), 1);
        assert_eq!(fuzzer_owners[0].0, fuzzer_key);
        let dash_wires: Vec<&ComputedWireGeom> = wires
            .iter()
            .filter(|w| {
                !w.is_ring2
                    && state
                        .live_graph
                        .runs
                        .get(&w.request_id)
                        .is_some_and(|r| r.endpoint_id == dash_ep)
            })
            .collect();
        let fuzzer_wires: Vec<&ComputedWireGeom> = wires
            .iter()
            .filter(|w| {
                !w.is_ring2
                    && state
                        .live_graph
                        .runs
                        .get(&w.request_id)
                        .is_some_and(|r| r.endpoint_id == fuzzer_ep)
            })
            .collect();
        assert_eq!(dash_wires.len(), 1, "Local-AI-Dash pod must emit 1 wire from its own Core");
        assert_eq!(fuzzer_wires.len(), 1, "FuzzerLLM pod must emit 1 wire from its own Core");

        // Core command sparks MUST anchor directly to their exact owning Core (NOT Vec2::ZERO!)
        for sp in state.live_graph.sparks.values() {
            if let SparkAnchor::Core(ref ck) = sp.anchor {
                let owner_pos = state.live_graph.core_pos_for_key(ck);
                assert!(
                    (sp.pos - owner_pos).length() < 260.0,
                    "Core spark '{}' for '{}' detached from owner Core at {:?} (spark at {:?})",
                    sp.label,
                    ck,
                    owner_pos,
                    sp.pos
                );
            }
        }
        assert!(
            state.live_graph.flint_particles.len() >= 16,
            "flint-and-steel burst must emit ballistic ember particles"
        );

        // Dragging a Core shifts its position and Auto-Arrange cleanly resets it
        let before_pos = state.live_graph.core_pos_for_key(k0);
        *state
            .live_graph
            .core_user_offsets
            .entry(k0.clone())
            .or_insert(Vec2::ZERO) += vec2(85.0, -40.0);
        let dragged_pos = state.live_graph.core_pos_for_key(k0);
        assert!((dragged_pos - (before_pos + vec2(85.0, -40.0))).length() < 0.01);
        state.auto_arrange();
        let reset_pos = state.live_graph.core_pos_for_key(k0);
        assert!((reset_pos - before_pos).length() < 0.01);

        // Focus Core filter dims non-focused wires cleanly
        let focused_wires = state.live_graph.build_wire_geometries(
            state.camera,
            vp,
            &state.selection,
            &state.hovered,
            None,
            Some(k0.as_str()),
        );
        assert!(focused_wires.iter().any(|w| w.owner_core_key == *k0 && w.alpha > 0.8));
        assert!(focused_wires.iter().any(|w| w.owner_core_key == *k1 && w.alpha < 0.3));
    }

    #[test]
    fn replay_preserves_true_wall_clock_concurrency_without_fake_petal_explosion() {
        // 120 sequential back-to-back ChatCompletions over 60 minutes (0.5s gap < 2.5s merge
        // threshold!) plus ONE genuine 3-way parallel burst at the end.
        let base = 1_700_000_000_000_i64;
        let mut spans = Vec::new();
        let mut cursor = base;
        for i in 0..120i64 {
            let dur = 29_500_i64; // 29.5s each, 0.5s gap -> 60 minutes in 1 continuous burst
            spans.push(LlmSpanSummary {
                span_id: format!("seq-{i}"),
                trace_id: format!("tr-{i}"),
                started_at_ms: cursor,
                ended_at_ms: cursor + dur,
                latency_ms: dur as f64,
                node: "local".to_string(),
                model: "Ornith-1.5-35B-A3B".to_string(),
                status_ok: true,
                status_code: Some(200),
                decode_tps: Some(95.0),
                completion_tokens: 400,
                ..Default::default()
            });
            cursor += dur + 500;
        }
        let seq_end_wall = cursor;

        // Genuine 3-way parallel burst on the same endpoint (1 Pod + 2 Petals)
        for p in 0..3i64 {
            spans.push(LlmSpanSummary {
                span_id: format!("par-{p}"),
                trace_id: format!("tr-par-{p}"),
                started_at_ms: seq_end_wall + 5_000 + p * 400,
                ended_at_ms: seq_end_wall + 25_000 + p * 400,
                latency_ms: 20_000.0,
                node: "local".to_string(),
                model: "Ornith-1.5-35B-A3B".to_string(),
                status_ok: true,
                status_code: Some(200),
                decode_tps: Some(42.0),
                completion_tokens: 300,
                ..Default::default()
            });
        }

        let mut state = SwarmCanvasState {
            mode: SwarmMode::Replay,
            ..Default::default()
        };
        state.replay.speed_idx = 3; // 120× fastest speed
        state.replay.playing = true;
        state.replay.schedule = ReplaySchedule::build(&spans);
        let par_start_s = state.replay.schedule.items[120].comp_start_s;

        // Every sequential span must strictly end BEFORE the next sequential span starts
        for i in 0..119 {
            assert!(
                state.replay.schedule.items[i].comp_end_s
                    < state.replay.schedule.items[i + 1].comp_start_s,
                "sequential spans {i} and {} must not overlap in compressed time",
                i + 1
            );
        }

        // Step across the entire 60-minute sequential run at 120× speed: ZERO fake petals!
        state.seek_replay(0.0, None);
        let mut max_petals_during_seq = 0usize;
        while state.replay.playhead_s < par_start_s - 0.1 && state.replay.playing {
            state.tick(0.05, None);
            if state.replay.playhead_s < par_start_s {
                max_petals_during_seq = max_petals_during_seq.max(state.replay_graph.petals.len());
            }
        }
        assert_eq!(
            max_petals_during_seq, 0,
            "120 back-to-back sequential ChatCompletions must produce 0 fake petals"
        );

        // Scrubbing into the middle of the sequential run must also show 1 Pod and 0 Petals
        state.seek_replay(par_start_s * 0.5, None);
        assert_eq!(state.replay_graph.pods.len(), 1);
        assert_eq!(state.replay_graph.petals.len(), 0);

        // Scrubbing into the genuine 3-way parallel burst MUST show 1 Pod + 2 Petals!
        state.seek_replay(par_start_s + 5.0, None);
        assert_eq!(state.replay_graph.pods.len(), 1);
        assert_eq!(
            state.replay_graph.petals.len(),
            2,
            "genuine 3-way parallel requests must show 1 Pod + 2 Ring-2 Petals"
        );
    }

    #[test]
    fn vendor_outlines_separate_kimi_claude_and_local_and_subagent_sparks_anchor_cleanly() {
        let mut graph = SwarmGraph::default();
        let kimi_col = graph.assign_endpoint_color("kimi", "k3.1-pro", EndpointBrand::Kimi);
        let claude_col =
            graph.assign_endpoint_color("anthropic", "claude-sonnet-4", EndpointBrand::Anthropic);
        let local_col =
            graph.assign_endpoint_color("local", "Qwen3-Coder-32B", EndpointBrand::LocalGpu);
        let nyx_col =
            graph.assign_endpoint_color("NYX", "Ornith-1.5-35B-A3B", EndpointBrand::LocalGpu);

        assert_ne!(kimi_col.to_hex(), local_col.to_hex());
        assert_ne!(kimi_col.to_hex(), nyx_col.to_hex());
        assert_ne!(claude_col.to_hex(), local_col.to_hex());
        assert_ne!(claude_col.to_hex(), kimi_col.to_hex());
        assert_eq!(kimi_col.to_hex(), 0x2563EB);
        assert_eq!(claude_col.to_hex(), 0xEA723D);

        // Dispatch a Kimi subagent run, stream a native tool call split across chunks,
        // and verify chunk 1 sparks `⌕ read_file` on Kimi's Pod while JSON argument chunks
        // refresh detail without spawning garbage sparks!
        let t0 = 5_000_000_i64;
        graph.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: t0,
                request_id: "kimi/k3.1-pro#1".to_string(),
                correlation_id: None,
                parent_request_id: None,
                orchestrator: "Antigravity · FuzzerLLM".to_string(),
                agent_name: Some("coder".to_string()),
                node: "kimi".to_string(),
                backend: BackendKind::Remote,
                model: "k3.1-pro".to_string(),
                asked_model: "kimi/k3.1-pro".to_string(),
                task_type: Some("fix".to_string()),
                peer_access: None,
                route_reason: None,
                attempt: Some(1),
                prompt_preview: "Fix OverviewView.tsx".to_string(),
                system_preview: None,
                stream: true,
                trace_id: None,
                span_id: None,
            },
            None,
        );
        graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: t0 + 100,
                request_id: "kimi/k3.1-pro#1".to_string(),
                correlation_id: None,
                node: "kimi".to_string(),
                model: "k3.1-pro".to_string(),
                token_kind: SwarmTokenKind::ToolCall,
                text: "read_file(".to_string(),
                decode_tps: 42.0,
            },
            None,
        );
        graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: t0 + 150,
                request_id: "kimi/k3.1-pro#1".to_string(),
                correlation_id: None,
                node: "kimi".to_string(),
                model: "k3.1-pro".to_string(),
                token_kind: SwarmTokenKind::ToolCall,
                text: "{\"path\":\"arena/web/src/OverviewView.tsx\"}".to_string(),
                decode_tps: 45.0,
            },
            None,
        );
        let pod_sparks: Vec<&ToolSpark> = graph
            .sparks
            .values()
            .filter(|s| matches!(s.anchor, SparkAnchor::Pod(_)))
            .collect();
        assert_eq!(
            pod_sparks.len(),
            1,
            "JSON continuation chunks must NOT spawn extra garbage sparks: {:?}",
            pod_sparks.iter().map(|s| &s.label).collect::<Vec<_>>()
        );
        assert_eq!(pod_sparks[0].label, "⌕ read_file");
        assert!(pod_sparks[0].detail.contains("OverviewView.tsx"));

        // Subagent verify command pulse (`verify:kimi:k3.1-pro` running `esbuild`) must also
        // anchor a `⌘ esbuild` spark straight onto Kimi's Pod!
        graph.ingest_event(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: t0 + 300,
                orchestrator: "Antigravity · FuzzerLLM".to_string(),
                goal: Some("Fix OverviewView.tsx".to_string()),
                status: "verifying".to_string(),
                active_task: Some("verify:kimi:k3.1-pro".to_string()),
                detail: Some(
                    "verifying · OverviewView.tsx via `esbuild arena/web/src/OverviewView.tsx` on kimi/k3.1-pro"
                        .to_string(),
                ),
                session_id: None,
            },
            None,
        );
        assert!(
            graph.sparks.values().any(|s| {
                matches!(s.anchor, SparkAnchor::Pod(_)) && s.label == "⌘ esbuild"
            }),
            "expected `⌘ esbuild` spark anchored to Kimi's Pod, got: {:?}",
            graph
                .sparks
                .values()
                .map(|s| (&s.anchor, &s.label))
                .collect::<Vec<_>>()
        );

        // Bare `"Antigravity"` Core arriving BEFORE OR AFTER workspace-qualified Cores
        // (`Local-AI-Dash`, `FuzzerLLM`) must NEVER spawn a 3rd bare `"Antigravity"` Core!
        let mut g2 = SwarmGraph::default();
        g2.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: t0,
                request_id: "local/Ornith#1".to_string(),
                correlation_id: None,
                parent_request_id: None,
                orchestrator: "Antigravity".to_string(),
                agent_name: None,
                node: "local".to_string(),
                backend: BackendKind::Unsloth,
                model: "Ornith-1.5-35B-A3B".to_string(),
                asked_model: "Ornith-1.5-35B-A3B".to_string(),
                task_type: None,
                peer_access: None,
                route_reason: None,
                attempt: None,
                prompt_preview: "fix".to_string(),
                system_preview: None,
                stream: true,
                trace_id: None,
                span_id: None,
            },
            None,
        );
        g2.ingest_event(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: t0 + 50,
                orchestrator: "Antigravity · FuzzerLLM".to_string(),
                goal: Some("Fuzz".to_string()),
                status: "active".to_string(),
                active_task: None,
                detail: None,
                session_id: Some("s1".to_string()),
            },
            None,
        );
        g2.ingest_event(
            &SwarmEvent::OrchestratorPulse {
                ts_ms: t0 + 60,
                orchestrator: "Antigravity · Local-AI-Dash".to_string(),
                goal: Some("Dash".to_string()),
                status: "active".to_string(),
                active_task: None,
                detail: None,
                session_id: Some("s2".to_string()),
            },
            None,
        );
        // Another bare `"Antigravity"` dispatch arriving AFTER workspace Cores exist:
        g2.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: t0 + 100,
                request_id: "nous/qwen#2".to_string(),
                correlation_id: None,
                parent_request_id: None,
                orchestrator: "Antigravity".to_string(),
                agent_name: None,
                node: "nous".to_string(),
                backend: BackendKind::Remote,
                model: "qwen".to_string(),
                asked_model: "nous/qwen".to_string(),
                task_type: None,
                peer_access: None,
                route_reason: None,
                attempt: None,
                prompt_preview: "code".to_string(),
                system_preview: None,
                stream: true,
                trace_id: None,
                span_id: None,
            },
            None,
        );
        let cores = g2.active_cores();
        assert_eq!(
            cores.len(),
            2,
            "bare Antigravity must NEVER coexist as a 3rd Core: {:?}",
            cores.iter().map(|(_, _, o)| &o.name).collect::<Vec<_>>()
        );
        assert!(cores.iter().all(|(_, _, o)| o.workspace.is_some()));
    }

    #[test]
    fn catch_all_tool_sparks_spawn_for_real_tools_and_ignore_passive_pulses() {
        let mut graph = SwarmGraph::default();
        let real_tools = [
            ("Bash", '⌘'),
            ("Read", '⌕'),
            ("Glob", '⌕'),
            ("mcp:murmur.delegate", '⚙'),
            ("custom_analyzer", '⚙'),
        ];
        for (idx, (tool, expected_glyph)) in real_tools.iter().enumerate() {
            graph.ingest_event(
                &SwarmEvent::OrchestratorPulse {
                    ts_ms: 100 + idx as i64,
                    orchestrator: "Antigravity".to_string(),
                    goal: None,
                    status: "active".to_string(),
                    active_task: Some((*tool).to_string()),
                    detail: None,
                    session_id: None,
                },
                None,
            );
            let found = graph
                .sparks
                .values()
                .find(|s| s.ts_ms == 100 + idx as i64)
                .unwrap_or_else(|| panic!("expected spark for tool {tool}"));
            assert!(
                matches!(found.anchor, SparkAnchor::Core(_)),
                "expected Core anchor for {tool}"
            );
            assert!(
                found.label.starts_with(*expected_glyph),
                "expected glyph '{expected_glyph}' for {tool}, got '{}'",
                found.label
            );
        }
        assert_eq!(graph.sparks.len(), real_tools.len());

        // Passive status pulses must NOT spawn noise sparks
        for (idx, passive) in [
            "Reasoning next step",
            "idle",
            "active",
            "planning",
            "thinking",
            "done",
            "waiting",
            "Spawned worker-1",
        ]
        .iter()
        .enumerate()
        {
            graph.ingest_event(
                &SwarmEvent::OrchestratorPulse {
                    ts_ms: 500 + idx as i64,
                    orchestrator: "Antigravity".to_string(),
                    goal: None,
                    status: "active".to_string(),
                    active_task: Some((*passive).to_string()),
                    detail: None,
                    session_id: None,
                },
                None,
            );
        }
        assert_eq!(
            graph.sparks.len(),
            real_tools.len(),
            "passive pulses must not spawn tool sparks"
        );
    }

    #[test]
    fn subagent_tool_call_and_verify_tokens_anchor_to_pod_or_petal() {
        let mut graph = SwarmGraph::default();
        // Parent Pod
        graph.ingest_event(
            &sample_dispatch("pod-r1", "local", "Coder-32B", None, Some("GUI Engineer")),
            None,
        );
        // Child Petal
        graph.ingest_event(
            &sample_dispatch("pet-r2", "local", "Coder-32B", Some("pod-r1"), Some("Verifier")),
            None,
        );
        let pod_id = pod_key_for_core("antigravity", "local", "Coder-32B");

        graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: 200,
                request_id: "pod-r1".to_string(),
                correlation_id: None,
                node: "local".to_string(),
                model: "Coder-32B".to_string(),
                token_kind: SwarmTokenKind::ToolCall,
                text: "Bash(cargo test)".to_string(),
                decode_tps: 80.0,
            },
            None,
        );
        graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: 210,
                request_id: "pet-r2".to_string(),
                correlation_id: None,
                node: "local".to_string(),
                model: "Coder-32B".to_string(),
                token_kind: SwarmTokenKind::ToolCall,
                text: "Read(router.rs)".to_string(),
                decode_tps: 90.0,
            },
            None,
        );
        graph.ingest_event(
            &SwarmEvent::Token {
                ts_ms: 220,
                request_id: "pet-r2".to_string(),
                correlation_id: None,
                node: "local".to_string(),
                model: "Coder-32B".to_string(),
                token_kind: SwarmTokenKind::ToolCall,
                text: "verify_pass(cargo test)".to_string(),
                decode_tps: 95.0,
            },
            None,
        );

        assert!(graph.sparks.values().any(|s| {
            s.anchor == SparkAnchor::Pod(pod_id.clone())
                && s.kind == SparkKind::Tool
                && s.label.contains("Bash")
        }));
        assert!(graph.sparks.values().any(|s| {
            s.anchor == SparkAnchor::Petal("pet-r2".to_string())
                && s.kind == SparkKind::Read
                && s.label.contains("Read")
        }));
        assert!(graph.sparks.values().any(|s| {
            s.anchor == SparkAnchor::Petal("pet-r2".to_string())
                && s.kind == SparkKind::VerifyPass
                && s.label == "✓ verify"
        }));
    }

    #[test]
    fn multihop_cross_vendor_chain_creates_pod_parent_and_resolves_deepseek_color() {
        let mut graph = SwarmGraph::default();
        // Level 2: Gemini Subagent Pod
        graph.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: 1000,
                request_id: "gem-sub".to_string(),
                correlation_id: None,
                parent_request_id: None,
                orchestrator: "Antigravity".to_string(),
                agent_name: Some("GUI Engineer".to_string()),
                node: "google".to_string(),
                backend: BackendKind::Remote,
                model: "gemini-2.5-pro".to_string(),
                asked_model: "google/gemini-2.5-pro".to_string(),
                task_type: Some("subagent".to_string()),
                peer_access: None,
                route_reason: None,
                attempt: Some(1),
                prompt_preview: "Upgrade swarm".to_string(),
                system_preview: None,
                stream: true,
                trace_id: None,
                span_id: None,
            },
            None,
        );
        // Level 3: Nous DeepSeek Grandchild Petal spawned by Gemini Pod
        graph.ingest_event(
            &SwarmEvent::Dispatch {
                ts_ms: 1050,
                request_id: "ds-child".to_string(),
                correlation_id: None,
                parent_request_id: Some("gem-sub".to_string()),
                orchestrator: "Antigravity".to_string(),
                agent_name: Some("DeepSeek Worker".to_string()),
                node: "nous".to_string(),
                backend: BackendKind::Remote,
                model: "deepseek/deepseek-v4-flash".to_string(),
                asked_model: "nous/deepseek/deepseek-v4-flash".to_string(),
                task_type: Some("code".to_string()),
                peer_access: None,
                route_reason: None,
                attempt: Some(1),
                prompt_preview: "Write helpers".to_string(),
                system_preview: None,
                stream: true,
                trace_id: None,
                span_id: None,
            },
            None,
        );

        let gem_pod_id = graph.runs["gem-sub"].endpoint_id.clone();
        let ds_petal = graph.petals.get("ds-child").expect("grandchild petal missing");
        assert_eq!(
            ds_petal.parent,
            PetalParent::Pod(gem_pod_id),
            "grandchild must link to Gemini Pod"
        );

        let resolved = graph.lookup_node_color(
            "nous",
            "deepseek/deepseek-v4-flash",
            BackendKind::Remote,
        );
        let expected_deepseek = BrandTextureAtlas::infer_model_only("deepseek/deepseek-v4-flash")
            .and_then(BrandIconKey::signature_color)
            .expect("deepseek signature color");
        assert_eq!(
            resolved.to_hex(),
            expected_deepseek.to_hex(),
            "lookup_node_color must return DeepSeek brand color, not generic Nous color"
        );
    }

#[test]
fn task_orb_lifecycle_and_heartbeat() {
    let mut graph = SwarmGraph::default();
    let mut sel: Option<SwarmSelection> = None;
    let mut focused: Option<String> = None;
    let hovered = HitTarget::Background;

    let recurring = ScheduledTaskRecord {
        id: "t-cron".to_string(),
        name: "Health Check".to_string(),
        orchestrator: "antigravity".to_string(),
        trigger_kind: TaskTriggerKind::Cron,
        action_kind: TaskActionKind::Shell,
        cron_expr: Some("*/5 * * * *".to_string()),
        state: TaskOrbState::Armed,
        ephemeral_oneshot: false,
        ..Default::default()
    };
    graph.ingest_event(
        &SwarmEvent::TaskOrb {
            ts_ms: 1000,
            task: Box::new(recurring.clone()),
            heartbeat: true,
        },
        None,
    );
    assert!(graph.task_orbs.contains_key("t-cron"));
    let orb = graph.task_orbs.get("t-cron").expect("task orb present");
    assert_eq!(orb.heartbeat_t, 1.0);
    assert!(matches!(orb.anchor, TaskOrbAnchor::Core(_)));

    // Step 12s: recurring task stays tethered at fade_t == 1.0 while heartbeat decays to 0
    for _ in 0..24 {
        let _ = graph.tick(0.5, 0.0, 1.0, None, &hovered, &mut sel, &mut focused);
    }
    let orb = graph.task_orbs.get("t-cron").expect("recurring stays tethered");
    assert_eq!(orb.fade_t, 1.0);
    assert_eq!(orb.heartbeat_t, 0.0);

    // Kill recurring task: fades out and prunes cleanly within 1s
    let mut killed = recurring;
    killed.state = TaskOrbState::Killed;
    graph.ingest_event(
        &SwarmEvent::TaskOrb {
            ts_ms: 2000,
            task: Box::new(killed),
            heartbeat: false,
        },
        None,
    );
    for _ in 0..10 {
        let _ = graph.tick(0.1, 0.0, 1.0, None, &hovered, &mut sel, &mut focused);
    }
    assert!(!graph.task_orbs.contains_key("t-cron"));

    // One-shot terminal task fades out cleanly after cooldown
    let oneshot = ScheduledTaskRecord {
        id: "t-once".to_string(),
        name: "One-shot Build".to_string(),
        orchestrator: "antigravity".to_string(),
        trigger_kind: TaskTriggerKind::OneShot,
        action_kind: TaskActionKind::Shell,
        state: TaskOrbState::Done,
        ephemeral_oneshot: true,
        ..Default::default()
    };
    graph.ingest_event(
        &SwarmEvent::TaskOrb {
            ts_ms: 3000,
            task: Box::new(oneshot),
            heartbeat: false,
        },
        None,
    );
    assert!(graph.task_orbs.contains_key("t-once"));
    for _ in 0..10 {
        let _ = graph.tick(0.5, 0.0, 1.0, None, &hovered, &mut sel, &mut focused);
    }
    assert!(graph.task_orbs.contains_key("t-once"));
    for _ in 0..10 {
        let _ = graph.tick(0.5, 0.0, 1.0, None, &hovered, &mut sel, &mut focused);
    }
    assert!(!graph.task_orbs.contains_key("t-once"));
}

#[test]
fn task_orb_never_steals_unrelated_orchestrator_core_and_keeps_owning_core_alive() {
    let mut graph = SwarmGraph::default();
    let mut sel: Option<SwarmSelection> = None;
    let mut focused: Option<String> = None;
    let hovered = HitTarget::Background;

    // FuzzerLLM is active; Local-AI-Dash has NOT pulsed yet when its cron arrives
    graph.ingest_event(
        &SwarmEvent::OrchestratorPulse {
            ts_ms: 1000,
            orchestrator: "Antigravity · FuzzerLLM".to_string(),
            goal: Some("Fuzzing".to_string()),
            status: "active".to_string(),
            active_task: Some("Running".to_string()),
            detail: None,
            session_id: Some("fuzz-1".to_string()),
        },
        None,
    );

    let dash_cron = ScheduledTaskRecord {
        id: "ext-sched-log".to_string(),
        name: "Log Scanner (5m)".to_string(),
        orchestrator: "Antigravity · Local-AI-Dash".to_string(),
        workspace: Some("/home/mario/Work/Local-AI-Dash".to_string()),
        trigger_kind: TaskTriggerKind::Cron,
        action_kind: TaskActionKind::External,
        cron_expr: Some("*/5 * * * *".to_string()),
        state: TaskOrbState::Armed,
        ephemeral_oneshot: false,
        ..Default::default()
    };
    graph.ingest_event(
        &SwarmEvent::TaskOrb {
            ts_ms: 1500,
            task: Box::new(dash_cron),
            heartbeat: true,
        },
        None,
    );

    let orb = graph.task_orbs.get("ext-sched-log").expect("cron orb present");
    assert_eq!(
        orb.anchor,
        TaskOrbAnchor::Core("antigravity · local-ai-dash".to_string()),
        "cron must anchor strictly to Local-AI-Dash, never stealing FuzzerLLM"
    );
    assert!(
        graph.orchestrators.contains_key("antigravity · local-ai-dash"),
        "owning standby Core should materialize for its armed task"
    );

    // Even after 12 seconds while Local-AI-Dash is idle and FuzzerLLM is active,
    // Local-AI-Dash stays alive because it holds an armed Task Card!
    for _ in 0..24 {
        let _ = graph.tick(0.5, 0.0, 1.0, None, &hovered, &mut sel, &mut focused);
    }
    assert!(graph.orchestrators.contains_key("antigravity · local-ai-dash"));
    assert_eq!(
        graph.task_orbs.get("ext-sched-log").unwrap().anchor,
        TaskOrbAnchor::Core("antigravity · local-ai-dash".to_string())
    );
}

#[test]
fn rounded_rim_port_attaches_flush_to_circular_core_and_rounded_cards_at_all_angles() {
    let center = Vec2::ZERO;
    let core_r = CORE_SIZE.x * 0.5;
    let half_pod = POD_SIZE * 0.5;
    let pod_r = 14.0_f32;
    let half_task = TASK_ORB_SIZE * 0.5;
    let task_r = 13.0_f32;

    for step in 0..36 {
        let deg = step as f32 * 10.0;
        let rad = deg.to_radians();
        let target = vec2(rad.cos() * 400.0, rad.sin() * 400.0);

        let (core_pt, _) = rounded_rect_rim_port(center, CORE_SIZE, core_r, target);
        let core_dist = (core_pt - center).length();
        assert!(
            (core_dist - core_r).abs() < 0.25,
            "core rim port at {deg}° drifted: {core_dist} vs {core_r}"
        );

        let (pod_pt, _) = rounded_rect_rim_port(center, POD_SIZE, pod_r, target);
        let pq_pod = vec2(
            (pod_pt.x.abs() - (half_pod.x - pod_r)).max(0.0),
            (pod_pt.y.abs() - (half_pod.y - pod_r)).max(0.0),
        );
        let pod_sdf = pq_pod.length()
            + (pod_pt.x.abs() - (half_pod.x - pod_r))
                .max(pod_pt.y.abs() - (half_pod.y - pod_r))
                .min(0.0)
            - pod_r;
        assert!(
            pod_sdf.abs() < 0.35,
            "pod rounded rim port at {deg}° missed boundary: sdf={pod_sdf}"
        );

        let (task_pt, _) = rounded_rect_rim_port(center, TASK_ORB_SIZE, task_r, target);
        let pq_task = vec2(
            (task_pt.x.abs() - (half_task.x - task_r)).max(0.0),
            (task_pt.y.abs() - (half_task.y - task_r)).max(0.0),
        );
        let task_sdf = pq_task.length()
            + (task_pt.x.abs() - (half_task.x - task_r))
                .max(task_pt.y.abs() - (half_task.y - task_r))
                .min(0.0)
            - task_r;
        assert!(
            task_sdf.abs() < 0.35,
            "task card rounded rim port at {deg}° missed boundary: sdf={task_sdf}"
        );
    }

    // Explicitly verify the 45° diagonals are never at the square corner (~103.2px).
    for deg in [45.0_f32, 135.0, 225.0, 315.0] {
        let rad = deg.to_radians();
        let target = vec2(rad.cos() * 400.0, rad.sin() * 400.0);
        let (pt, _) = rounded_rect_rim_port(center, CORE_SIZE, core_r, target);
        assert!(
            pt.length() < core_r + 1.0,
            "core diagonal at {deg}° exceeded circle radius ({core_r}): {}",
            pt.length()
        );
    }
}

#[test]
fn zero_overlaps_including_task_cards_multicore_and_high_count() {
    let mut state = SwarmCanvasState::default();
    state.seed_multicore_demo();
    let graph = &mut state.live_graph;
    let hovered = HitTarget::Background;
    let mut sel = None;
    let mut focused = None;
    for _ in 0..90 {
        let _ = graph.tick(0.05, 0.0, 1.0, None, &hovered, &mut sel, &mut focused);
    }

    let mut boxes: Vec<(String, Rect)> = Vec::new();
    for (k, cpos, _) in graph.active_cores() {
        boxes.push((format!("core:{k}"), Rect::from_center_size(cpos, CORE_SIZE)));
    }
    for pod in graph.ordered_pods() {
        boxes.push((format!("pod:{}", pod.id), Rect::from_center_size(pod.pos, POD_SIZE)));
    }
    for petal in graph.ordered_petals() {
        boxes.push((
            format!("petal:{}", petal.request_id),
            Rect::from_center_size(petal.pos, PETAL_SIZE),
        ));
    }
    for sp in graph.ordered_sparks() {
        boxes.push((
            format!("spark:{}", sp.id),
            Rect::from_center_size(sp.pos, SPARK_SIZE),
        ));
    }
    for orb in graph.ordered_task_orbs() {
        boxes.push((
            format!("task:{}", orb.task.id),
            Rect::from_center_size(orb.pos, TASK_ORB_SIZE),
        ));
    }

    for i in 0..boxes.len() {
        for j in (i + 1)..boxes.len() {
            let a = boxes[i].1;
            let b = boxes[j].1;
            let overlaps = a.min.x < b.max.x
                && a.max.x > b.min.x
                && a.min.y < b.max.y
                && a.max.y > b.min.y;
            assert!(
                !overlaps,
                "multicore overlap between {} ({a:?}) and {} ({b:?})",
                boxes[i].0, boxes[j].0
            );
        }
    }

    // 7-Task-Card stress test on a single Core: verify compact <=3-column grid and zero overlaps.
    let mut g7 = SwarmGraph::default();
    g7.ingest_event(
        &SwarmEvent::OrchestratorPulse {
            ts_ms: 1000,
            orchestrator: "Antigravity".to_string(),
            goal: Some("Stress test".to_string()),
            status: "active".to_string(),
            active_task: None,
            detail: None,
            session_id: None,
        },
        None,
    );
    for idx in 0..7 {
        let task = ScheduledTaskRecord {
            id: format!("stress-task-{idx}"),
            name: format!("Task {idx}"),
            orchestrator: "Antigravity".to_string(),
            trigger_kind: TaskTriggerKind::Cron,
            action_kind: TaskActionKind::External,
            cron_expr: Some("*/5 * * * *".to_string()),
            state: TaskOrbState::Armed,
            ..Default::default()
        };
        g7.ingest_event(
            &SwarmEvent::TaskOrb {
                ts_ms: 1000 + idx as i64,
                task: Box::new(task),
                heartbeat: false,
            },
            None,
        );
    }
    for _ in 0..60 {
        let _ = g7.tick(0.05, 0.0, 1.0, None, &hovered, &mut sel, &mut focused);
    }

    let orbs: Vec<_> = g7.ordered_task_orbs();
    assert_eq!(orbs.len(), 7);
    let mut distinct_rows: Vec<f32> = Vec::new();
    for orb in &orbs {
        if !distinct_rows.iter().any(|&ry| (ry - orb.pos.y).abs() < 8.0) {
            distinct_rows.push(orb.pos.y);
        }
    }
    assert!(
        distinct_rows.len() >= 2,
        "7 task cards should wrap into multiple rows (<=3 cols), got {} row(s)",
        distinct_rows.len()
    );
    for i in 0..orbs.len() {
        let a = Rect::from_center_size(orbs[i].pos, TASK_ORB_SIZE);
        for j in (i + 1)..orbs.len() {
            let b = Rect::from_center_size(orbs[j].pos, TASK_ORB_SIZE);
            let overlaps = a.min.x < b.max.x
                && a.max.x > b.min.x
                && a.min.y < b.max.y
                && a.max.y > b.min.y;
            assert!(
                !overlaps,
                "task card stress overlap between {} and {}",
                orbs[i].task.id, orbs[j].task.id
            );
        }
    }
}

#[test]
fn task_cards_reserve_dragged_positions_before_automatic_siblings() {
    let mut graph = SwarmGraph::default();
    for id in ["auto", "dragged", "untouched", "below", "middle", "last"] {
        graph.upsert_task_orb(ScheduledTaskRecord {
            id: id.into(), orchestrator: "Codex".into(), state: TaskOrbState::Armed,
            ..Default::default()
        }, false);
    }
    graph.layout_task_orbs(true);
    let destination = graph.task_orbs["auto"].pos;
    let untouched = graph.task_orbs["untouched"].pos;
    let below = graph.task_orbs["below"].pos;
    let dragged = graph.task_orbs.get_mut("dragged").unwrap();
    dragged.user_offset = destination - dragged.target_pos;
    dragged.target_pos = destination;
    dragged.pos = destination;
    for _ in 0..3 {
        graph.layout_task_orbs(true);
        assert_eq!(graph.task_orbs["dragged"].pos, destination);
        assert_eq!(graph.task_orbs["untouched"].pos, untouched);
        assert_eq!(graph.task_orbs["below"].pos, below);
        let d = graph.task_orbs["auto"].pos - destination;
        assert!(d.x.abs() >= TASK_ORB_SIZE.x || d.y.abs() >= TASK_ORB_SIZE.y);
    }
}

#[test]
fn task_cards_clear_dense_mixed_anchors_and_moving_parents() {
    let mut graph = SwarmGraph::default();
    graph.ingest_event(&sample_dispatch("worker", "local", "model", None, None), None);
    graph.ingest_event(&sample_dispatch("child", "local", "model", Some("worker"), None), None);
    let pod_id = graph.runs["worker"].endpoint_id.clone();
    let core = graph.core_pos_for_key("antigravity");
    let pod = graph.pods.get_mut(&pod_id).unwrap();
    pod.target_pos = core + vec2(230.0, 60.0);
    pod.pos = core + vec2(0.0, 220.0);
    let child = graph.petals.get_mut("child").unwrap();
    child.target_pos = core + vec2(-215.0, 97.0);
    child.pos = core + vec2(225.0, 220.0);

    // All three grids start near the same row. Several manually positioned
    // cards request exactly the same location within the parent's bounds.
    for i in 0..54 {
        let id = format!("dense-{i}");
        graph.upsert_task_orb(ScheduledTaskRecord {
            id: id.clone(), orchestrator: "Antigravity".into(),
            parent_request_id: [None, Some("worker"), Some("child")][i % 3].map(str::to_owned),
            state: TaskOrbState::Armed, ..Default::default()
        }, false);
        if i == 0 || i == 3 {
            let orb = graph.task_orbs.get_mut(&id).unwrap();
            orb.user_offset = vec2(216.0 - (i / 3) as f32 * 216.0, -234.0 + (i / 3) as f32 * 14.0);
        }
    }
    let check = |g: &SwarmGraph, target: bool| {
        let mut boxes = vec![Rect::from_center_size(core, CORE_SIZE)];
        for pod in g.pods.values() {
            boxes.push(Rect::from_center_size(if target { pod.target_pos } else { pod.pos }, POD_SIZE));
        }
        for child in g.petals.values() {
            boxes.push(Rect::from_center_size(if target { child.target_pos } else { child.pos }, PETAL_SIZE));
        }
        for orb in g.ordered_task_orbs() {
            let pos = if target { orb.target_pos } else { orb.pos };
            let card = Rect::from_center_size(pos, TASK_ORB_SIZE);
            assert!(boxes.iter().all(|other| !card.intersects(other)), "overlap at {}", orb.task.id);
            boxes.push(card);
        }
    };
    graph.layout_task_orbs(true);
    check(&graph, true);
    check(&graph, false);
    let targets: Vec<_> = graph.task_orbs.values().map(|orb| orb.target_pos).collect();
    for orb in graph.task_orbs.values_mut() { orb.spawn_t = 1.0; }
    for _ in 0..8 {
        let pod = graph.pods.get_mut(&pod_id).unwrap();
        pod.pos = pod.pos.lerp(pod.target_pos, 0.25);
        graph.layout_task_orbs(false);
        check(&graph, false);
        assert!(graph.task_orbs.values().map(|orb| orb.target_pos).eq(targets.iter().copied()));
    }
    for _ in 0..12 {
        graph.tick(0.016, 0.0, 1.0, None, &HitTarget::Background, &mut None, &mut None);
        check(&graph, true);
        check(&graph, false);
    }
}

#[test]
fn wire_and_task_conduit_endpoints_seat_on_rims_and_never_cut_through_nodes() {
    let mut state = SwarmCanvasState::default();
    state.seed_multicore_demo();
    let graph = &mut state.live_graph;
    let hovered = HitTarget::Background;
    let mut sel = None;
    let mut focused = None;
    for _ in 0..60 {
        let _ = graph.tick(0.05, 0.0, 1.0, None, &hovered, &mut sel, &mut focused);
    }

    let core_r = CORE_SIZE.x * 0.5;
    let cores = graph.active_cores();
    let camera = SwarmCamera {
        pan: Vec2::ZERO,
        zoom: 1.0,
        ..SwarmCamera::default()
    };
    let vp_center = Vec2::ZERO;
    let wires = graph.build_wire_geometries(camera, vp_center, &sel, &hovered, None, focused.as_deref());
    assert!(!wires.is_empty(), "expected wires in multicore demo");

    for w in &wires {
        if !w.is_ring2 {
            let core_pos = graph.core_pos_for_key(&w.owner_core_key);
            let start_dist = (w.p0_screen - core_pos).length();
            assert!(
                start_dist <= core_r + 1.0,
                "Ring-1 wire {} starts outside Core rim: {start_dist} > {core_r}",
                w.wire_key
            );
            for step in 2..=8 {
                let t = step as f32 / 10.0;
                let pt = cubic_bezier(w.p0_screen, w.p1_screen, w.p2_screen, w.p3_screen, t);
                let d = (pt - core_pos).length();
                assert!(
                    d >= core_r - 2.0,
                    "Ring-1 wire {} cuts through Core interior at t={t}: {d}",
                    w.wire_key
                );
            }
        } else {
            // Ensure Ring-2 wires stay well clear of all Core interiors.
            for step in 2..=8 {
                let t = step as f32 / 10.0;
                let pt = cubic_bezier(w.p0_screen, w.p1_screen, w.p2_screen, w.p3_screen, t);
                for (ck, cpos, _) in &cores {
                    let d = (pt - *cpos).length();
                    assert!(
                        d >= core_r - 2.0,
                        "Ring-2 wire {} cuts through Core {ck} at t={t}: {d}",
                        w.wire_key
                    );
                }
            }
        }
    }

    for orb in graph.ordered_task_orbs() {
        if let TaskOrbAnchor::Core(ref ck) = orb.anchor {
            let core_pos = graph.core_pos_for_key(ck);
            let (raw_a, _) = rounded_rect_rim_port(core_pos, CORE_SIZE, core_r, orb.pos);
            let d = (raw_a - core_pos).length();
            assert!(
                d <= core_r + 1.0,
                "Task conduit {} starts outside Core rim: {d} > {core_r}",
                orb.task.id
            );
        }
    }
}

#[test]
fn spark_zoom_parity_and_orphan_pruning_prevent_floating_tethers() {
    assert!((SPARK_MIN_ZOOM - 0.36).abs() < 1e-6);

    let mut graph = SwarmGraph::default();
    graph.ingest_event(&sample_dispatch("sp-r1", "local", "ModelA", None, None), None);
    let pod_key = pod_key_for_core("antigravity", "local", "ModelA");
    assert!(graph.pods.contains_key(&pod_key));

    let anchor = SparkAnchor::Pod(pod_key.clone());
    assert!(graph.spark_anchor_alive(&anchor));

    // Drop the pod fade_t below threshold and verify spark_anchor_alive flips false and tick prunes it.
    graph.sparks.insert(
        "orphan-spark".to_string(),
        ToolSpark {
            id: "orphan-spark".to_string(),
            order_idx: 1,
            anchor: anchor.clone(),
            label: "read".to_string(),
            detail: String::new(),
            kind: SparkKind::Tool,
            ts_ms: 1_700_000_000_000,
            pos: vec2(100.0, 100.0),
            target_pos: vec2(100.0, 100.0),
            spawn_t: 1.0,
            fade_t: 1.0,
            cooldown_elapsed: 0.0,
        },
    );
    graph.pods.remove(&pod_key);
    assert!(!graph.spark_anchor_alive(&anchor));

    let hovered = HitTarget::Background;
    let mut sel = None;
    let mut focused = None;
    let _ = graph.tick(0.05, 0.0, 1.0, None, &hovered, &mut sel, &mut focused);
    assert!(
        !graph.sparks.contains_key("orphan-spark"),
        "tick() must prune sparks whose anchor is no longer alive"
    );
}

#[test]
fn cron_countdown_auto_rolls_past_now() {
    let now_ms = 1_700_000_000_000_i64;
    let task = ScheduledTaskRecord {
        id: "cron-roll".to_string(),
        name: "Roll Test".to_string(),
        trigger_kind: TaskTriggerKind::Cron,
        cron_expr: Some("*/5 * * * *".to_string()),
        next_run_at_ms: Some(now_ms - 60_000),
        state: TaskOrbState::Armed,
        ..Default::default()
    };

    let rolled = effective_next_run_ms(&task, now_ms).expect("should roll forward");
    assert!(
        rolled > now_ms,
        "effective_next_run_ms should roll past now_ms ({now_ms}), got {rolled}"
    );
}

#[test]
fn startup_hydration_skips_already_finished_ephemeral_commands_and_terminal_runs() {
    let mut graph = SwarmGraph::default();
    let done_cmd = ScheduledTaskRecord {
        id: "ext-cmd-old-done".to_string(),
        name: "Finished command".to_string(),
        orchestrator: "Antigravity · Local-AI-Dash".to_string(),
        trigger_kind: TaskTriggerKind::OneShot,
        action_kind: TaskActionKind::Shell,
        state: TaskOrbState::Done,
        ephemeral_oneshot: true,
        ..Default::default()
    };
    let running_cmd = ScheduledTaskRecord {
        id: "ext-cmd-live".to_string(),
        name: "Live command".to_string(),
        orchestrator: "Antigravity · Local-AI-Dash".to_string(),
        trigger_kind: TaskTriggerKind::OneShot,
        action_kind: TaskActionKind::Shell,
        state: TaskOrbState::Running,
        ephemeral_oneshot: true,
        ..Default::default()
    };
    let armed_cron = ScheduledTaskRecord {
        id: "ext-sched-hourly".to_string(),
        name: "Hourly cron".to_string(),
        orchestrator: "Antigravity · Local-AI-Dash".to_string(),
        trigger_kind: TaskTriggerKind::Cron,
        action_kind: TaskActionKind::External,
        state: TaskOrbState::Armed,
        ephemeral_oneshot: false,
        ..Default::default()
    };
    graph.sync_tasks(&[done_cmd, running_cmd, armed_cron]);
    assert!(
        !graph.task_orbs.contains_key("ext-cmd-old-done"),
        "already-done ephemeral command must not spawn on GUI open"
    );
    assert!(graph.task_orbs.contains_key("ext-cmd-live"));
    assert!(graph.task_orbs.contains_key("ext-sched-hourly"));

    // Terminal summary from before GUI open must not spawn a stale pod, while in-flight does.
    let done_run = SwarmRunSummary {
        request_id: "req-old-done".to_string(),
        correlation_id: None,
        parent_request_id: None,
        orchestrator: "Antigravity · Local-AI-Dash".to_string(),
        agent_name: None,
        node: "local".to_string(),
        backend: BackendKind::Strata,
        model: "qwen4".to_string(),
        asked_model: "strata/qwen4".to_string(),
        task_type: None,
        peer_access: None,
        route_reason: None,
        attempt: None,
        phase: SwarmPhase::Done,
        started_at_ms: 1000,
        ended_at_ms: Some(2000),
        prompt_preview: String::new(),
        system_preview: None,
        thinking_preview: String::new(),
        output_preview: String::new(),
        tool_preview: String::new(),
        decode_tps: 60.0,
        latency_ms: 1000.0,
        ttft_ms: Some(100.0),
        prompt_tokens: 10,
        completion_tokens: 20,
        reasoning_tokens: 0,
        status_code: 200,
        error: None,
        trace_id: None,
    };
    let mut live_run = done_run.clone();
    live_run.request_id = "req-live".to_string();
    live_run.phase = SwarmPhase::Streaming;
    live_run.ended_at_ms = None;

    let mut peer = live_run.clone();
    peer.request_id = "live-peer".into();
    peer.orchestrator = "Thisbe · Alex".into();
    peer.task_type = Some("peer".into());
    peer.peer_access = Some(murmur_core::PeerAccess { nodes: 1, models: 2 });
    graph.hydrate_from_summaries(&[peer], None);
    assert_eq!(peer_capacity(&graph, "thisbe · alex").unwrap().label(), "1 node · 2 models");

    let mut child = live_run.clone();
    child.request_id = "child".into();
    child.parent_request_id = Some("req-live".into());
    let mut nested = child.clone();
    nested.request_id = "nested".into();
    nested.parent_request_id = Some("child".into());
    graph.hydrate_from_summaries(&[child, live_run, nested, done_run], None);
    assert_eq!(graph.petals["nested"].parent, PetalParent::Petal("child".into()));
    assert!(
        !graph.runs.contains_key("req-old-done"),
        "already-finished run must not materialize as a fresh pod on GUI open"
    );
    assert!(graph.runs.contains_key("req-live"));
}

#[test]
fn cli_brand_wins_over_model() {
    assert_eq!(infer_endpoint_brand("antigravity-cli", "gemini", BackendKind::Remote, None, None), EndpointBrand::Antigravity);
    assert_eq!(infer_endpoint_brand("codex-cli", "default", BackendKind::Remote, None, None), EndpointBrand::OpenAi);
    assert_eq!(infer_endpoint_brand("claude-cli", "default", BackendKind::Remote, None, None), EndpointBrand::Anthropic);
}

#[test]
fn test_activity_kinds() {
    assert_eq!(activity_kind("mcp__server__ping", "ping"), SparkKind::Mcp);
    assert_eq!(activity_kind("mcp:read", "read"), SparkKind::Mcp);
    assert_eq!(activity_kind("read_file", "/a/SKILL.md"), SparkKind::Skill);
    assert_eq!(activity_kind("read_file", "/a/SKILL.md.bak"), SparkKind::Read);
    assert_eq!(activity_kind("bash", "echo SKILL.md"), SparkKind::Tool);
    assert_eq!(activity_kind("apply_patch", "diff ..."), SparkKind::Write);
    assert_eq!(activity_kind("permission_request", "..."), SparkKind::Permission);
    assert_eq!(activity_kind("context_compaction", "..."), SparkKind::Compact);
}

#[test]
fn snapshot_deletion_kills_orb_and_clears_selection() {
    let mut s = SwarmCanvasState::default();
    let mut live = LiveDataState {
        task_snapshot: Some(0), task_snapshot_gen: 1, ..Default::default()
    };
    let id = "task-1".to_string();
    live.scheduled_tasks.push(ScheduledTaskRecord {
        id: id.clone(),
        trigger_kind: TaskTriggerKind::Cron,
        state: TaskOrbState::Armed,
        ..Default::default()
    });
    s.ingest_live(&live);
    assert!(s.live_graph.task_orbs.contains_key(&id));
    s.selection = Some(SwarmSelection::TaskOrb(id.clone()));

    live.scheduled_tasks.clear();
    live.task_snapshot_gen += 1;
    live.swarm_last_seq = 2;
    live.task_snapshot = Some(2);
    live.swarm_events.push_back(crate::client::SequencedSwarmEvent {
        seq: 2,
        event: SwarmEvent::TaskOrb {
            ts_ms: 123,
            task: Box::new(ScheduledTaskRecord {
                id: id.clone(),
                trigger_kind: TaskTriggerKind::Cron,
                state: TaskOrbState::Armed,
                ..Default::default()
            }),
            heartbeat: true,
        },
    });
    s.ingest_live(&live);
    assert_eq!(
        s.live_graph.task_orbs[&id].task.state,
        TaskOrbState::Killed
    );
    for _ in 0..30 {
        s.tick(0.1, None);
    }
    assert!(s.live_graph.task_orbs.is_empty());
    assert!(s.selection.is_none());
}

#[test]
fn flint_follows_the_solved_tether_in_all_four_directions_and_after_a_drag() {
    let mut graph = SwarmGraph::default();
    let key = "codex".to_owned();
    graph.upsert_orchestrator(&SwarmOrchestratorState { name:"Codex".into(), ..Default::default() });
    let labels = ["top", "bottom", "left", "right"];
    for label in labels {
        graph.spawn_or_refresh_spark(SparkAnchor::Core(key.clone()), SparkKind::Tool,
            label.into(), String::new(), 1);
    }
    assert!(graph.flint_flashes.is_empty());
    graph.solve_layout_immediate(None);
    let check = |g: &SwarmGraph, index: usize, label: &str| {
        let origin = g.core_pos_for_key(&key);
        let pos = g.sparks.values().find(|sp| sp.label == label).unwrap().pos;
        let expected = rounded_rect_rim_port(origin, CORE_SIZE, CORE_SIZE.x * 0.5, pos).0;
        let flash = g.flint_flashes[index].pos;
        assert!((flash - expected).length() < 0.01);
        flash - origin
    };
    assert!(check(&graph, 0, "top").y < 0.0);
    assert!(check(&graph, 1, "bottom").y > 0.0);
    assert!(check(&graph, 2, "left").x < 0.0);
    assert!(check(&graph, 3, "right").x > 0.0);
    graph.core_user_offsets.insert(key.clone(), vec2(80.0, 20.0));
    graph.spawn_or_refresh_spark(SparkAnchor::Core(key.clone()), SparkKind::Tool,
        "right".into(), String::new(), 2);
    graph.solve_layout_immediate(None);
    assert!(check(&graph, 4, "right").x > 0.0);
}

#[test]
fn shell_card_flashes_at_the_bottom_conduit_once_and_never_on_snapshot() {
    let mut graph = SwarmGraph::default();
    let task = ScheduledTaskRecord {
        id:"cmd".into(), orchestrator:"Codex".into(), state:TaskOrbState::Running,
        action_kind: TaskActionKind::Shell, last_run_at_ms:Some(123), ..Default::default()
    };
    let start = SwarmEvent::TaskOrb { ts_ms:123, task:Box::new(task.clone()), heartbeat:true };
    graph.ingest_event(&start, None);
    graph.maybe_spawn_pulse_spark("codex", 123, Some("Bash"), None);
    graph.tick(0.016, 0.0, 1.0, None, &HitTarget::Background, &mut None, &mut None);
    let origin = graph.core_pos_for_key("codex");
    assert_eq!(graph.flint_flashes.len(), 1);
    assert!(graph.flint_flashes[0].pos.y > origin.y);
    let port = rounded_rect_rim_port(origin, CORE_SIZE, CORE_SIZE.x * 0.5, graph.task_orbs["cmd"].pos).0;
    assert!((port - graph.flint_flashes[0].pos).length() < 0.01);
    graph.ingest_event(&start, None);
    graph.sync_tasks(&[task]);
    graph.solve_layout_immediate(None);
    assert_eq!(graph.flint_flashes.len(), 1);
}

#[test]
fn a_removed_action_never_flashes_at_an_unrelated_node() {
    let mut g = SwarmGraph::default();
    g.upsert_orchestrator(&SwarmOrchestratorState { name:"Codex".into(), ..Default::default() });
    g.spawn_or_refresh_spark(SparkAnchor::Core("codex".into()), SparkKind::Tool,
        "gone".into(), String::new(), 42);
    g.sparks.clear();
    g.solve_layout_immediate(None);
    assert!(g.flint_flashes.is_empty() && g.flint_particles.is_empty());
}

#[test]
fn cross_vendor_children_keep_their_own_wire_and_output_motion() {
    let mut graph = SwarmGraph::default();
    let mut parent = sample_dispatch("parent", "codex-cli", "default", None, None);
    if let SwarmEvent::Dispatch { backend, .. } = &mut parent { *backend = BackendKind::Remote; }
    graph.ingest_event(&parent, None);
    graph.node_color_map.insert("local".into(), SEMANTIC_PURPLE);
    graph.ingest_event(&sample_dispatch("child", "local", "Gemma", Some("parent"), None), None);
    graph.solve_layout_immediate(None);
    let wires = graph.build_wire_geometries(SwarmCamera::default(), Vec2::ZERO, &None, &HitTarget::Background, None, None);
    let child = wires.iter().find(|w| w.request_id == "child").unwrap();
    assert!(child.is_ring2);
    assert_eq!(child.brand, EndpointBrand::LocalGpu);
    assert_eq!(child.node_color, SEMANTIC_PURPLE);
    assert!(!graph.wire_anims["child"].sweep.active());
    graph.ingest_event(&SwarmEvent::Token {
        ts_ms: 1_700_000_000_100, request_id: "child".into(), correlation_id: None,
        node: "local".into(), model: "Gemma".into(), token_kind: SwarmTokenKind::Output,
        text: "worker output".into(), decode_tps: 32.0,
    }, None);
    assert!(graph.wire_anims["child"].sweep.active());
    assert!(!graph.wire_anims["parent"].sweep.active());
}

fn worker_chunk(id: &str, delta_ms: i64, kind: SwarmTokenKind, text: &str, rate: f64) -> SwarmEvent {
    SwarmEvent::Token {
        ts_ms: 1_700_000_000_000 + delta_ms,
        request_id: id.into(), correlation_id: None, node: "worker".into(), model: "m".into(),
        token_kind: kind, text: text.into(), decode_tps: rate,
    }
}

#[test]
fn tools_and_idle_gaps_are_not_worker_decode_time() {
    let mut graph = SwarmGraph::default();
    graph.ingest_event(&sample_dispatch("worker", "worker", "m", None, None), None);
    let chunk = |delta, kind, text: &str, rate| worker_chunk("worker", delta, kind, text, rate);
    graph.ingest_event(&chunk(100, SwarmTokenKind::ToolCall, "read_file(file)", 23.0), None);
    graph.ingest_event(&chunk(200, SwarmTokenKind::Thinking, "", 20.0), None);
    let run = &graph.runs["worker"];
    assert_eq!(run.effective_completion_tokens(), 0);
    assert_eq!(run.ttft_ms, None);
    assert_eq!(run.effective_tps(), 0.0);
    assert_eq!(run.tool_buf, "read_file(file)");
    graph.ingest_event(&chunk(60_000, SwarmTokenKind::Thinking, "reason", 0.0), None);
    assert_eq!(graph.runs["worker"].ttft_ms, Some(60_000.0));
    assert_eq!(graph.runs["worker"].effective_tps(), 0.0);
    graph.ingest_event(&chunk(60_500, SwarmTokenKind::Output, &"x".repeat(36), 0.0), None);
    let run = &graph.runs["worker"];
    assert!((run.effective_tps() - 20.0).abs() < 0.01);
    assert!(run_speed_label(run).starts_with('~'));
    let tokens = run.effective_completion_tokens();
    graph.ingest_event(&chunk(60_600, SwarmTokenKind::ToolCall, "write_file(x)", 80.0), None);
    assert_eq!(graph.runs["worker"].effective_tps(), 0.0);
    assert_eq!(graph.runs["worker"].effective_completion_tokens(), tokens);
    graph.ingest_event(&chunk(61_000, SwarmTokenKind::Output, "more", 0.0), None);
    assert_eq!(graph.runs["worker"].effective_tps(), 0.0);
    graph.ingest_event(&chunk(61_500, SwarmTokenKind::Output, "data", 42.0), None);
    let run = graph.runs.get_mut("worker").unwrap();
    assert_eq!(run.effective_tps(), 42.0);
    run.burst.as_mut().unwrap().received = Instant::now() - Duration::from_secs(4);
    assert_eq!(run.effective_tps(), 0.0);
    graph.ingest_event(&chunk(75_000, SwarmTokenKind::Output, "resumed", 0.0), None);
    assert_eq!(graph.runs["worker"].effective_tps(), 0.0);
}

#[test]
fn late_final_text_is_readable_without_reviving_or_timing_a_finished_worker() {
    let mut graph = SwarmGraph::default();
    let mut dispatch = sample_dispatch("worker", "worker", "m", None, None);
    if let SwarmEvent::Dispatch { stream, .. } = &mut dispatch { *stream = false; }
    graph.ingest_event(&dispatch, None);
    assert!(output_placeholder(&graph.runs["worker"]).contains("final response"));
    graph.ingest_event(&SwarmEvent::Complete {
        ts_ms: 1_700_000_010_000, request_id: "worker".into(), correlation_id: None,
        node: "worker".into(), model: "m".into(), ok: true, status_code: 200, latency_ms: 10_000.0,
        ttft_ms: None, decode_tps: 0.0, prompt_tokens: 0, completion_tokens: 0, reasoning_tokens: 0,
        error: None, trace_id: None,
    }, None);
    assert_eq!(output_placeholder(&graph.runs["worker"]), "No output text was shared.");
    graph.ingest_event(&worker_chunk("worker", 10_001, SwarmTokenKind::Output, "final text", 0.0), None);
    let run = &graph.runs["worker"];
    assert_eq!(run.phase, SwarmPhase::Done);
    assert_eq!(run.ttft_ms, None);
    assert_eq!(run.effective_tps(), 0.0);
    assert_eq!(run_rolling_preview(Some(run), 2, 24).0, vec!["final text"]);
}

#[test]
fn worker_pod_and_nested_inspectors_show_only_the_selected_stream() {
    let mut ctx = Context::new();
    ctx.set_accessibility(true);
    let brands = BrandTextureAtlas::load(&mut ctx);
    let mut state = SwarmCanvasState::default();
    let graph = &mut state.live_graph;
    for (id, parent, speed) in [("root", None, 0.0), ("child", Some("root"), 12.0), ("nested", Some("child"), 27.0)] {
        let mut event = sample_dispatch(id, id, "m", parent, Some(id));
        if let SwarmEvent::Dispatch { task_type, .. } = &mut event { *task_type = Some("subagent".into()); }
        graph.ingest_event(&event, None);
        graph.ingest_event(&worker_chunk(id, 100, SwarmTokenKind::Output, &format!("text from {id}"), speed), None);
    }
    let pod = &graph.pods[&graph.runs["root"].endpoint_id];
    assert_eq!(graph.pod_endpoint_stats(pod).1, 0.0, "a parent does not decode its child's text");
    let root = SwarmSelection::Pod(pod.id.clone());
    let agg = graph.aggregate_metrics();
    for (index, id) in ["root", "child", "nested"].into_iter().enumerate() {
        state.selection = Some(if index == 0 { root.clone() } else { SwarmSelection::Petal(id.into()) });
        state.inspector_stream_filter = InspectorStreamFilter::Thinking;
        ctx.begin_frame(vec2(1280.0, 800.0), 1.0, index as f64 * 0.1, &[]);
        draw_right_inspector_panel(
            &mut ctx, rect(860.0, 32.0, 400.0, 710.0), Material::THICK, AccentPreset::default(),
            &brands, &mut state, &LiveDataState::default(), agg,
        );
        let text: Vec<_> = ctx.access_nodes().iter().filter(|n| n.label.starts_with("text from ")).collect();
        assert_eq!(text.len(), 1);
        assert_eq!(text[0].label, format!("text from {id}"));
        assert!(text[0].rect.max.y < 450.0, "worker output should appear above telemetry");
        let prompt = ctx.access_nodes().iter().find(|n| n.label == format!("Prompt for {id}")).unwrap();
        assert!(prompt.rect.max.y < text[0].rect.min.y);
        ctx.end_frame();

        state.inspector_stream_filter = InspectorStreamFilter::Prompt;
        ctx.begin_frame(vec2(1280.0, 800.0), 1.0, index as f64 * 0.1 + 0.05, &[]);
        draw_right_inspector_panel(
            &mut ctx, rect(860.0, 32.0, 320.0, 710.0), Material::THICK, AccentPreset::default(),
            &brands, &mut state, &LiveDataState::default(), agg,
        );
        let prompts: Vec<_> = ctx.access_nodes().iter().filter(|n| n.label.starts_with("Prompt for ")).collect();
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0].label, format!("Prompt for {id}"));
        assert!(!ctx.access_nodes().iter().any(|n| n.label.starts_with("text from ") || n.label == "System instructions"));
        ctx.end_frame();
    }
}

#[test]
fn private_progress_belongs_to_one_active_owner_and_never_estimates_tokens() {
    let mut graph = SwarmGraph::default();
    let id = "private-37";
    let start = 1_700_000_000_000;
    let progress = |key: &str, ts_ms, chunks| SwarmEvent::PrivateProgress {
        request_id: key.to_owned(), ts_ms, chunks,
    };
    graph.ingest_event(&progress(id, start, 1), None);
    assert!(graph.runs.is_empty());
    graph.ingest_event(&peer_dispatch(id, "Alex", None), None);
    graph.ingest_event(&peer_dispatch("borrow", "Alex", None), None);
    graph.ingest_event(&progress("borrow", start, 1), None);
    assert_eq!(graph.runs["borrow"].private_chunks, 0);
    graph.ingest_event(&progress(id, start - 1, 1), None);
    assert_eq!(private_status(&graph.runs[id]), "Awaiting reply");
    graph.ingest_event(&progress(id, start + 1, 3), None);
    graph.ingest_event(&progress(id, start + 2, 2), None);
    graph.ingest_event(&SwarmEvent::Token {
        ts_ms: start + 3, request_id: id.into(), correlation_id: None, node: "local".into(),
        model: "shared-model".into(), token_kind: SwarmTokenKind::Output,
        text: "private content".into(), decode_tps: 8.0,
    }, None);
    let run = &graph.runs[id];
    assert_eq!(private_status(run), "3 response chunks");
    assert_eq!(run.phase, SwarmPhase::Streaming);
    assert!(run.output_buf.is_empty());
    assert_eq!(run.decode_tps, 0.0);
    assert_eq!(run.completion_tokens, 0);
    graph.runs.get_mut(id).unwrap().phase = SwarmPhase::Done;
    graph.ingest_event(&progress(id, start + 4, 9), None);
    assert_eq!(graph.runs[id].private_chunks, 3);
    assert_eq!(private_status(&graph.runs[id]), "Reply sent");
}

#[test]
fn benchmark_never_crosses_model_tags_machines_or_failed_retests() {
    let mut graph = SwarmGraph::default();
    let mut dispatch = sample_dispatch("bench", "NYX", "coder:7b", None, None);
    if let SwarmEvent::Dispatch { backend, .. } = &mut dispatch { *backend = BackendKind::Remote; }
    graph.ingest_event(&dispatch, None);
    let run = &graph.runs["bench"];
    let record = |model: &str, engine: &str, date: &str, status: &str| -> BenchmarkRecord {
        serde_json::from_value(serde_json::json!({
            "model_id": model, "engine": engine, "status":status,
            "decode_tok_s": 22.5, "last_tested":date
        })).unwrap()
    };
    let mut records = vec![
        record("coder:7b","remote:other","2026-12-01T08:00:00Z","PASSED"),
        record("coder:70b","remote:NYX","2026-12-01T08:00:00Z","PASSED"),
    ];
    assert!(match_model_eval_and_bench(run, &[], &records).is_none());
    records.push(record("coder:7b","remote:NYX","2026-12-01T08:00:00Z","PASSED"));
    assert!(match_model_eval_and_bench(run, &[], &records).is_some());
    records.push(record("coder:7b","remote:NYX","2026-12-02T08:00:00Z","ERROR"));
    assert!(match_model_eval_and_bench(run, &[], &records).is_none());
}

#[test]
fn recovered_prompt_belongs_only_to_the_original_local_worker() {
    let mut graph = SwarmGraph::default();
    let mut dispatch = sample_dispatch("child", "codex", "m", None, None);
    if let SwarmEvent::Dispatch { task_type, prompt_preview, .. } = &mut dispatch {
        *task_type = Some("subagent".into());
        prompt_preview.clear();
    }
    let prompt = |id: &str, started_at_ms, text: &str| SwarmEvent::WorkerPrompt {
        request_id: id.into(), started_at_ms, text: text.into(),
    };
    graph.ingest_event(&dispatch, None);
    let start = graph.runs["child"].started_at_ms;
    let phase = graph.runs["child"].phase;
    graph.ingest_event(&prompt("missing", start, "orphan"), None);
    graph.ingest_event(&prompt("child", start - 1, "stale"), None);
    assert_eq!(graph.runs.len(), 1);
    assert!(graph.runs["child"].prompt_preview.is_empty());
    graph.ingest_event(&prompt("child", start, "initial"), None);
    graph.ingest_event(&prompt("child", start, "second"), None);
    let run = &graph.runs["child"];
    assert_eq!(run.prompt_preview, "initial");
    assert_eq!(run.phase, phase);
    assert_eq!(run.completion_tokens, 0);
    assert!(run.output_buf.is_empty());
    graph.ingest_event(&peer_dispatch("private-37", "Alex", None), None);
    graph.runs.get_mut("private-37").unwrap().prompt_preview.clear();
    graph.ingest_event(&prompt("private-37", start, "peer"), None);
    let peer = &graph.runs["private-37"];
    assert!(peer.prompt_preview.is_empty());
    assert!(endpoint_inspector_copy_text(peer, InspectorStreamFilter::Prompt).is_none());
}

#[test]
fn command_anchors_follow_late_workers_and_survive_their_exit() {
    let mut graph = SwarmGraph::default();
    let owner = "Antigravity · Studio";
    let key = SwarmGraph::normalize_orch_key(owner);
    let mut other = sample_dispatch("other", "codex", "m", None, None);
    if let SwarmEvent::Dispatch { orchestrator, .. } = &mut other {
        *orchestrator = "Codex · Studio".into();
    }
    graph.ingest_event(&other, None);
    let task = |id: &str, parent: &str| ScheduledTaskRecord {
        id: id.into(), name: "cd".into(), workspace: Some("/work/Studio".into()),
        orchestrator: owner.into(), parent_request_id: Some(parent.into()),
        is_external: true, ephemeral_oneshot: true, state: TaskOrbState::Running,
        action_kind: TaskActionKind::Shell, trigger_kind: TaskTriggerKind::OneShot,
        updated_at_ms: 1_700_000_000_000, ..Default::default()
    };
    graph.sync_tasks(&[task("a", "cli-1"), task("b", "nested")]);
    assert_eq!(graph.task_orbs["a"].anchor, TaskOrbAnchor::Core(key.clone()));
    for (id, parent) in [("cli-1", None), ("nested", Some("cli-1"))] {
        let mut event = sample_dispatch(id, "codex-cli", "m", parent, Some(id));
        if let SwarmEvent::Dispatch { task_type, orchestrator, .. } = &mut event {
            *task_type = Some("subagent".into());
            *orchestrator = owner.into();
        }
        graph.ingest_event(&event, None);
    }
    graph.layout_task_orbs(true);
    let pod = graph.task_orbs["a"].anchor.clone();
    let petal = graph.task_orbs["b"].anchor.clone();
    assert!(matches!(pod, TaskOrbAnchor::Pod(_)));
    assert_eq!(petal, TaskOrbAnchor::Petal("nested".into()));
    for id in ["cli-1", "nested"] {
        graph.runs.get_mut(id).unwrap().phase = SwarmPhase::Done;
    }
    let mut selection = None;
    let mut focused = None;
    for _ in 0..120 {
        graph.tick(0.25, 0.0, 1.0, None, &HitTarget::Background, &mut selection, &mut focused);
    }
    assert!(graph.task_orb_anchor_pos(&pod).is_none());
    assert!(graph.task_orb_anchor_pos(&petal).is_none());
    for orb in graph.task_orbs.values() {
        assert_eq!(orb.anchor, TaskOrbAnchor::Core(key.clone()));
        assert_eq!(graph.task_orb_anchor_pos(&orb.anchor), Some(graph.core_pos_for_key(&key)));
        assert_ne!(graph.core_pos_for_key(&key), Vec2::ZERO);
    }
}
