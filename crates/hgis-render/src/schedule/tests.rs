//! 渲染调度（脏标记、按需渲染、帧预算/降级、运动预测、预取队列、HUD）单元测试。

use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::camera::Camera;

use super::*;

fn camera_at(center_x: f64, center_y: f64, scale: f64) -> Camera {
    let mut camera = Camera::new(center_x, center_y, 1000.0, 800.0).expect("相机");
    camera.set_scale(scale).expect("缩放");
    camera
}

#[test]
fn dirty_flags_bitops_and_labels() {
    assert!(DirtyFlags::EMPTY.is_empty());
    assert_eq!(DirtyFlags::EMPTY.label(), "无");
    assert_eq!(DirtyFlags::ALL.reasons().len(), DirtyReason::ALL.len());
    // 每个原因占唯一一位，合并后等于 ALL
    let mut combined = DirtyFlags::EMPTY;
    for reason in DirtyReason::ALL {
        let single = DirtyFlags::from_reason(reason);
        assert_eq!(single.bits(), reason.bit());
        assert!(single.contains_reason(reason));
        assert_eq!(single.reasons(), vec![reason]);
        assert_eq!(reason.to_string(), reason.label());
        combined |= single;
    }
    assert_eq!(combined, DirtyFlags::ALL);
    assert_eq!(combined.bits(), DirtyFlags::ALL.bits());

    let mut flags = DirtyFlags::CAMERA | DirtyFlags::LAYERS;
    assert!(flags.contains(DirtyFlags::CAMERA));
    assert!(flags.contains(DirtyFlags::CAMERA | DirtyFlags::LAYERS));
    assert!(!flags.contains(DirtyFlags::DATA));
    assert_eq!(
        flags.reasons(),
        vec![DirtyReason::Camera, DirtyReason::Layers]
    );
    assert_eq!(flags.label(), "相机+图层");

    flags.insert(DirtyFlags::STYLE);
    assert_eq!(flags.label(), "相机+图层+样式");
    flags.remove(DirtyFlags::LAYERS);
    assert_eq!(
        flags.reasons(),
        vec![DirtyReason::Camera, DirtyReason::Style]
    );
    flags.set_reason(DirtyReason::Resource);
    assert!(flags.contains_reason(DirtyReason::Resource));
    assert_eq!(
        flags & DirtyFlags::RESOURCE,
        DirtyFlags::from_reason(DirtyReason::Resource)
    );

    // 常量与 from_reason 一致
    assert_eq!(
        DirtyFlags::CAMERA,
        DirtyFlags::from_reason(DirtyReason::Camera)
    );
    assert_eq!(
        DirtyFlags::EXPLICIT,
        DirtyFlags::from_reason(DirtyReason::Explicit)
    );
    assert_eq!(
        DirtyFlags::RESIZE,
        DirtyFlags::from_reason(DirtyReason::Resize)
    );
}

#[test]
fn frame_budget_limits_and_validation() {
    let budget = FrameBudget::default();
    assert!((budget.target_frame_ms - 1000.0 / 60.0).abs() < 1e-9);
    assert_eq!(budget.cpu_budget_ms, 8.0);
    assert_eq!(budget.max_uploads_per_frame, 4);
    assert_eq!(budget.max_requests_per_frame, 16);
    assert_eq!(budget.max_draw_calls, 2048);
    assert!(budget.validate().is_ok());
    assert_eq!(FrameBudget::new(), budget);

    // 校验：非有限/非正/CPU 预算超过目标帧间隔/额度为 0
    for bad in [
        budget.with_target_frame_ms(f64::NAN),
        budget.with_target_frame_ms(f64::INFINITY),
        budget.with_target_frame_ms(0.0),
        budget.with_target_frame_ms(-16.0),
        budget.with_cpu_budget_ms(0.0),
        budget.with_cpu_budget_ms(-1.0),
        budget.with_cpu_budget_ms(f64::NAN),
        budget.with_cpu_budget_ms(20.0),
        budget.with_max_uploads_per_frame(0),
        budget.with_max_requests_per_frame(0),
        budget.with_max_draw_calls(0),
    ] {
        assert!(
            matches!(bad.validate(), Err(HgisError::InvalidInput(_))),
            "应拒绝预算 {bad:?}"
        );
    }
    // CPU 预算等于目标帧间隔合法
    assert!(
        budget
            .with_cpu_budget_ms(budget.target_frame_ms)
            .validate()
            .is_ok()
    );

    // 上传限额
    let mut state = FrameBudgetState::new();
    assert_eq!(state.remaining_uploads(&budget), 4);
    for expected in 1..=4 {
        assert!(state.try_upload(&budget));
        assert_eq!(state.uploads(), expected);
    }
    assert!(!state.try_upload(&budget), "第 5 次上传应被拒绝");
    assert_eq!(state.uploads(), 4);
    assert!(state.uploads_exhausted(&budget));
    assert_eq!(state.remaining_uploads(&budget), 0);
    assert!(!state.over_budget(&budget), "限额控制不视为超预算");

    // 请求限额：不足时全部不消耗
    let mut state = FrameBudgetState::new();
    assert!(state.try_requests(&budget, 0));
    assert!(state.try_requests(&budget, 10));
    assert_eq!(state.requests(), 10);
    assert!(!state.try_requests(&budget, 7), "10+7 > 16 应整体拒绝");
    assert_eq!(state.requests(), 10);
    assert!(state.try_requests(&budget, 6));
    assert!(state.requests_exhausted(&budget));
    assert_eq!(state.remaining_requests(&budget), 0);
    assert!(!state.try_requests(&budget, 1));

    // 每帧 begin 重置
    state.record_draw_calls(99);
    state.record_cpu_ms(3.5);
    assert_eq!(state.draw_calls(), 99);
    assert!((state.cpu_ms() - 3.5).abs() < 1e-12);
    state.begin();
    assert_eq!(state.uploads(), 0);
    assert_eq!(state.requests(), 0);
    assert_eq!(state.draw_calls(), 0);
    assert_eq!(state.cpu_ms(), 0.0);

    // 超预算：CPU 超过预算或 draw call 超过上限（等于不超）
    let mut state = FrameBudgetState::new();
    state.record_cpu_ms(8.0);
    assert!(!state.over_budget(&budget), "等于 CPU 预算不算超");
    state.record_cpu_ms(8.01);
    assert!(state.over_budget(&budget));
    state.record_cpu_ms(f64::NAN);
    assert!(state.over_budget(&budget), "非有限值不覆盖已有耗时");
    state.begin();
    state.record_cpu_ms(-2.0);
    assert_eq!(state.cpu_ms(), 0.0, "负数耗时忽略");
    state.record_draw_calls(2048);
    assert!(!state.over_budget(&budget));
    state.record_draw_calls(2049);
    assert!(state.over_budget(&budget));

    // 真实消耗记录不受限额截断
    state.begin();
    state.record_uploads(9);
    state.record_requests(40);
    assert_eq!(state.uploads(), 9);
    assert_eq!(state.requests(), 40);
}

#[test]
fn scheduler_on_demand_skips_when_idle_and_renders_on_dirty() {
    let mut scheduler = RenderScheduler::new(SchedulerConfig::default()).expect("调度器");
    assert_eq!(scheduler.mode(), RenderMode::OnDemand);
    assert_eq!(scheduler.mode().label(), "按需");
    assert_eq!(RenderMode::Continuous.label(), "连续");
    assert!(scheduler.is_idle());
    assert!(!scheduler.needs_frame());
    assert!(!scheduler.is_dirty());

    let base = Instant::now();
    // 空闲：跳过，不消耗预算
    let decision = scheduler.begin_frame(base);
    assert_eq!(
        decision,
        FrameDecision::Skip {
            next_poll_in: Duration::from_millis(DEFAULT_IDLE_POLL_MS)
        }
    );
    assert!(decision.is_skip() && !decision.is_render());
    assert!(decision.reasons().is_empty());
    assert_eq!(decision.degrade(), DegradeAction::None);
    let stats = scheduler.stats();
    assert_eq!(stats.frames_skipped, 1);
    assert_eq!(stats.frames_rendered, 0);
    assert!(stats.idle);
    assert_eq!(scheduler.idle_since(), Some(base));
    assert_eq!(scheduler.last_render_at(), None);

    // 相机脏：渲染一帧并清脏
    scheduler.mark_reason(DirtyReason::Camera);
    assert!(scheduler.is_dirty() && scheduler.needs_frame() && !scheduler.is_idle());
    let decision = scheduler.begin_frame(base + Duration::from_millis(16));
    assert_eq!(
        decision,
        FrameDecision::Render {
            reasons: DirtyFlags::CAMERA,
            degrade: DegradeAction::None
        }
    );
    assert!(decision.is_render());
    assert!(!scheduler.is_dirty(), "begin_frame 后脏标记清空");
    assert_eq!(scheduler.last_reasons(), DirtyFlags::CAMERA);
    assert_eq!(scheduler.idle_since(), None);
    let degrade = scheduler.end_frame(FrameOutcome {
        cpu_ms: 2.0,
        uploads: 1,
        requests: 2,
        draw_calls: 10,
        presented: true,
    });
    assert_eq!(degrade, DegradeAction::None);
    let stats = scheduler.stats();
    assert_eq!(stats.frames_rendered, 1);
    assert_eq!(stats.frames_skipped, 1);
    assert_eq!(stats.budget.cpu_ms(), 2.0);
    assert_eq!(stats.budget.uploads(), 1);
    assert_eq!(stats.budget.requests(), 2);
    assert_eq!(stats.budget.draw_calls(), 10);
    assert!(stats.idle, "渲染完成且无新脏标记后回到空闲");

    // 再次空闲
    let idle_at = base + Duration::from_millis(32);
    assert!(scheduler.begin_frame(idle_at).is_skip());
    assert_eq!(scheduler.idle_since(), Some(idle_at));
    assert_eq!(scheduler.stats().frames_skipped, 2);

    // 显式请求重绘
    scheduler.request_redraw();
    let decision = scheduler.begin_frame(base + Duration::from_millis(48));
    assert_eq!(decision.reasons(), DirtyFlags::EXPLICIT);
    scheduler.end_frame(FrameOutcome::default());

    // 多个脏原因合并
    scheduler.mark_dirty(DirtyFlags::CAMERA | DirtyFlags::LAYERS | DirtyFlags::DATA);
    let decision = scheduler.begin_frame(base + Duration::from_millis(64));
    assert_eq!(
        decision.reasons(),
        DirtyFlags::CAMERA | DirtyFlags::LAYERS | DirtyFlags::DATA
    );
    assert_eq!(decision.reasons().label(), "相机+图层+数据");
    scheduler.end_frame(FrameOutcome::default());

    // 连续模式：每帧渲染，无脏时原因记为空
    scheduler.set_mode(RenderMode::Continuous);
    assert!(scheduler.is_dirty(), "切换模式标记显式脏");
    let decision = scheduler.begin_frame(base + Duration::from_millis(80));
    assert!(decision.is_render());
    assert_eq!(decision.reasons(), DirtyFlags::EXPLICIT);
    scheduler.end_frame(FrameOutcome::default());
    let decision = scheduler.begin_frame(base + Duration::from_millis(96));
    assert!(decision.is_render());
    assert!(decision.reasons().is_empty(), "连续模式无脏也渲染");
    scheduler.end_frame(FrameOutcome::default());
    assert!(scheduler.needs_frame());
    assert!(!scheduler.is_idle());

    // 切回按需：标脏一次后恢复空闲
    scheduler.set_mode(RenderMode::OnDemand);
    assert!(
        scheduler
            .begin_frame(base + Duration::from_millis(112))
            .is_render()
    );
    scheduler.end_frame(FrameOutcome::default());
    assert!(
        scheduler
            .begin_frame(base + Duration::from_millis(128))
            .is_skip()
    );

    // 清脏不触发渲染
    scheduler.mark_reason(DirtyReason::Style);
    scheduler.clear_dirty();
    assert!(scheduler.is_idle());
    assert!(
        scheduler
            .begin_frame(base + Duration::from_millis(144))
            .is_skip()
    );

    // 配置校验
    for bad in [
        SchedulerConfig::default().with_idle_poll_ms(0),
        SchedulerConfig::default().with_idle_poll_ms(5001),
        SchedulerConfig::default().with_degrade_after_frames(0),
        SchedulerConfig::default().with_degrade_after_frames(601),
        SchedulerConfig::default().with_recover_after_frames(0),
        SchedulerConfig::default().with_recover_after_frames(3601),
        SchedulerConfig::default().with_motion_horizon_ms(-1.0),
        SchedulerConfig::default().with_motion_horizon_ms(5001.0),
        SchedulerConfig::default().with_motion_horizon_ms(f64::NAN),
        SchedulerConfig::default().with_min_motion_px_per_s(-1.0),
        SchedulerConfig::default().with_min_motion_px_per_s(f64::NAN),
        SchedulerConfig::default().with_budget(FrameBudget::default().with_max_draw_calls(0)),
    ] {
        assert!(
            matches!(RenderScheduler::new(bad), Err(HgisError::InvalidInput(_))),
            "应拒绝配置 {bad:?}"
        );
    }

    // Default 与 new(默认配置) 行为一致
    let mut defaulted = RenderScheduler::default();
    assert!(defaulted.begin_frame(base).is_skip());
}

#[test]
fn scheduler_frame_budget_degrade_and_recover() {
    let budget = FrameBudget::default()
        .with_cpu_budget_ms(8.0)
        .with_max_draw_calls(100)
        .with_max_uploads_per_frame(2)
        .with_max_requests_per_frame(4);
    let config = SchedulerConfig::default()
        .with_mode(RenderMode::Continuous)
        .with_budget(budget)
        .with_degrade_after_frames(2)
        .with_recover_after_frames(3);
    let mut scheduler = RenderScheduler::new(config).expect("调度器");
    let base = Instant::now();
    let mut now = base;
    let mut next_frame = |scheduler: &mut RenderScheduler, outcome: FrameOutcome| {
        now += Duration::from_millis(16);
        let decision = scheduler.begin_frame(now);
        assert!(decision.is_render(), "连续模式应渲染");
        scheduler.end_frame(outcome)
    };
    let normal = FrameOutcome {
        cpu_ms: 2.0,
        uploads: 1,
        requests: 1,
        draw_calls: 10,
        presented: true,
    };
    let over_cpu = FrameOutcome {
        cpu_ms: 9.0,
        ..normal
    };

    assert_eq!(scheduler.degrade(), DegradeAction::None);
    // 连续超预算：2 帧降一级
    assert_eq!(next_frame(&mut scheduler, over_cpu), DegradeAction::None);
    assert_eq!(scheduler.degrade(), DegradeAction::None, "1 帧未达阈值");
    assert_eq!(
        next_frame(&mut scheduler, over_cpu),
        DegradeAction::ReducePrefetch
    );
    assert_eq!(
        next_frame(&mut scheduler, over_cpu),
        DegradeAction::ReducePrefetch
    );
    assert_eq!(
        next_frame(&mut scheduler, over_cpu),
        DegradeAction::LowerLod
    );
    assert_eq!(
        next_frame(&mut scheduler, over_cpu),
        DegradeAction::LowerLod
    );
    assert_eq!(
        next_frame(&mut scheduler, over_cpu),
        DegradeAction::SkipLabels
    );
    // 已到最高级：不再升级/不再增加降级次数
    assert_eq!(
        next_frame(&mut scheduler, over_cpu),
        DegradeAction::SkipLabels
    );
    assert_eq!(
        next_frame(&mut scheduler, over_cpu),
        DegradeAction::SkipLabels
    );
    let stats = scheduler.stats();
    assert_eq!(stats.over_budget_frames, 8);
    assert_eq!(stats.degrade_events, 3);
    assert_eq!(stats.recover_events, 0);
    assert_eq!(stats.degrade, DegradeAction::SkipLabels);

    // 降级动作语义
    assert!(!DegradeAction::None.is_degraded());
    assert!(!DegradeAction::None.skip_prefetch());
    assert!(DegradeAction::ReducePrefetch.is_degraded());
    assert!(DegradeAction::ReducePrefetch.skip_prefetch());
    assert!(!DegradeAction::ReducePrefetch.lower_lod());
    assert!(DegradeAction::LowerLod.skip_prefetch() && DegradeAction::LowerLod.lower_lod());
    assert!(!DegradeAction::LowerLod.skip_labels());
    assert!(
        DegradeAction::SkipLabels.skip_prefetch()
            && DegradeAction::SkipLabels.lower_lod()
            && DegradeAction::SkipLabels.skip_labels()
    );
    assert_eq!(DegradeAction::SkipLabels.next(), DegradeAction::SkipLabels);
    assert_eq!(DegradeAction::None.previous(), DegradeAction::None);
    assert_eq!(DegradeAction::None.label(), "正常");
    assert_eq!(DegradeAction::ReducePrefetch.label(), "减少预取");
    assert_eq!(DegradeAction::LowerLod.label(), "降低 LOD");
    assert_eq!(DegradeAction::SkipLabels.label(), "跳过标注");

    // 连续正常 3 帧恢复一级，逐级回到正常
    assert_eq!(
        next_frame(&mut scheduler, normal),
        DegradeAction::SkipLabels
    );
    assert_eq!(
        next_frame(&mut scheduler, normal),
        DegradeAction::SkipLabels
    );
    assert_eq!(next_frame(&mut scheduler, normal), DegradeAction::LowerLod);
    assert_eq!(next_frame(&mut scheduler, normal), DegradeAction::LowerLod);
    assert_eq!(next_frame(&mut scheduler, normal), DegradeAction::LowerLod);
    assert_eq!(
        next_frame(&mut scheduler, normal),
        DegradeAction::ReducePrefetch
    );
    assert_eq!(
        next_frame(&mut scheduler, normal),
        DegradeAction::ReducePrefetch
    );
    assert_eq!(
        next_frame(&mut scheduler, normal),
        DegradeAction::ReducePrefetch
    );
    assert_eq!(next_frame(&mut scheduler, normal), DegradeAction::None);
    assert_eq!(next_frame(&mut scheduler, normal), DegradeAction::None);
    let stats = scheduler.stats();
    assert_eq!(stats.recover_events, 3);
    assert_eq!(stats.degrade_events, 3);
    assert_eq!(stats.degrade, DegradeAction::None);

    // 单次超预算（未达阈值）后恢复不降级
    let mut scheduler = RenderScheduler::new(config).expect("调度器");
    let mut now = base;
    let mut next = |scheduler: &mut RenderScheduler, outcome: FrameOutcome| {
        now += Duration::from_millis(16);
        scheduler.begin_frame(now);
        scheduler.end_frame(outcome)
    };
    assert_eq!(next(&mut scheduler, over_cpu), DegradeAction::None);
    for _ in 0..5 {
        assert_eq!(next(&mut scheduler, normal), DegradeAction::None);
    }
    assert_eq!(scheduler.stats().degrade_events, 0);
    assert_eq!(scheduler.stats().over_budget_frames, 1);

    // draw call / 上传 / 请求超限同样触发降级（阈值 1 帧）
    let fast = SchedulerConfig::default()
        .with_mode(RenderMode::Continuous)
        .with_budget(budget)
        .with_degrade_after_frames(1);
    for over in [
        FrameOutcome {
            cpu_ms: 1.0,
            uploads: 0,
            requests: 0,
            draw_calls: 101,
            presented: true,
        },
        FrameOutcome {
            cpu_ms: 1.0,
            uploads: 3,
            requests: 0,
            draw_calls: 1,
            presented: true,
        },
        FrameOutcome {
            cpu_ms: 1.0,
            uploads: 0,
            requests: 5,
            draw_calls: 1,
            presented: true,
        },
    ] {
        let mut scheduler = RenderScheduler::new(fast).expect("调度器");
        scheduler.begin_frame(base);
        let degrade = scheduler.end_frame(over);
        assert_eq!(
            degrade,
            DegradeAction::ReducePrefetch,
            "超限应降级: {over:?}"
        );
        // 帧结束报告保留真实消耗（即使超过限额）
        let state = scheduler.budget_state();
        assert_eq!(state.uploads(), over.uploads);
        assert_eq!(state.requests(), over.requests);
        assert_eq!(state.draw_calls(), over.draw_calls);
    }
    // 恰好等于限额不算超预算
    let mut scheduler = RenderScheduler::new(fast).expect("调度器");
    scheduler.begin_frame(base);
    let degrade = scheduler.end_frame(FrameOutcome {
        cpu_ms: 8.0,
        uploads: 2,
        requests: 4,
        draw_calls: 100,
        presented: true,
    });
    assert_eq!(degrade, DegradeAction::None);
    assert_eq!(scheduler.stats().over_budget_frames, 0);

    // 新帧开始时预算消耗清零
    scheduler.begin_frame(base + Duration::from_millis(16));
    assert_eq!(scheduler.budget_state().uploads(), 0);
    assert_eq!(scheduler.budget_state().requests(), 0);
    assert_eq!(scheduler.budget_state().draw_calls(), 0);
    assert_eq!(scheduler.budget_state().cpu_ms(), 0.0);
}

#[test]
fn viewport_predictor_velocity_direction_and_zoom() {
    let base = Instant::now();
    let mut predictor = ViewportPredictor::new(200.0, 4.0).expect("预测器");
    assert_eq!(predictor.horizon_ms(), 200.0);
    assert_eq!(predictor.min_speed_px(), 4.0);
    assert!(!predictor.is_moving());
    assert_eq!(predictor.velocity(), [0.0, 0.0]);

    // 首次采样无预测
    let mut camera = camera_at(0.0, 0.0, 1.0);
    assert_eq!(predictor.observe(&camera, base), None);

    // 以 1000 世界单位/秒向东移动：提前量 200ms → 预测中心 +200
    camera.set_center(100.0, 0.0).expect("移动");
    let plan = predictor
        .observe(&camera, base + Duration::from_millis(100))
        .expect("应预测到移动");
    assert_eq!(plan.direction, [1.0, 0.0]);
    assert!((plan.speed_px_per_s - 1000.0).abs() < 1e-6);
    assert!((plan.lead_world - 200.0).abs() < 1e-6);
    assert!((plan.horizon_ms - 200.0).abs() < 1e-9);
    assert!((plan.predicted_center[0] - 300.0).abs() < 1e-6);
    assert!(plan.predicted_center[1].abs() < 1e-9);
    assert!((plan.predicted_scale - 1.0).abs() < 1e-9);
    assert!(predictor.is_moving());
    assert_eq!(predictor.velocity(), [1000.0, 0.0]);

    // 匀速继续：平滑后速度仍为 1000，预测中心 200+200=400
    camera.set_center(200.0, 0.0).expect("移动");
    let plan = predictor
        .observe(&camera, base + Duration::from_millis(200))
        .expect("匀速移动");
    assert!((plan.predicted_center[0] - 400.0).abs() < 1e-6);
    assert!((plan.speed_px_per_s - 1000.0).abs() < 1e-6);

    // 斜向移动：方向归一化
    camera.set_center(300.0, 100.0).expect("斜向移动");
    let plan = predictor
        .observe(&camera, base + Duration::from_millis(300))
        .expect("斜向移动");
    let norm = plan.direction[0].hypot(plan.direction[1]);
    assert!((norm - 1.0).abs() < 1e-9);
    assert!(plan.direction[0] > 0.0 && plan.direction[1] > 0.0);

    // 同一时刻重复采样被忽略（不除零）
    assert_eq!(
        predictor.observe(&camera, base + Duration::from_millis(300)),
        None
    );

    // 停顿超过 1 秒：重置速度并返回 None
    assert_eq!(
        predictor.observe(&camera, base + Duration::from_millis(1400)),
        None
    );
    assert_eq!(predictor.velocity(), [0.0, 0.0]);
    assert!(!predictor.is_moving());

    // 静止阈值：单次静止后平滑速度减半，低于阈值即返回 None
    let mut slow = ViewportPredictor::new(200.0, 900.0).expect("预测器");
    let mut camera = camera_at(0.0, 0.0, 1.0);
    assert_eq!(slow.observe(&camera, base), None);
    camera.set_center(100.0, 0.0).expect("移动");
    assert!(
        slow.observe(&camera, base + Duration::from_millis(100))
            .is_some()
    );
    // 静止：raw 0 → 平滑 500 < 900
    let plan = slow.observe(&camera, base + Duration::from_millis(200));
    assert_eq!(plan, None);
    assert!(!slow.is_moving());

    // 缩放预测：scale 1.0 → 1.1（100ms），zoom_rate = ln(1.1)/0.1 ≈ 0.953/s
    let mut zoom = ViewportPredictor::new(200.0, 4.0).expect("预测器");
    let mut camera = camera_at(0.0, 0.0, 1.0);
    assert_eq!(zoom.observe(&camera, base), None);
    camera.set_scale(1.1).expect("放大");
    let plan = zoom
        .observe(&camera, base + Duration::from_millis(100))
        .expect("缩放变化也应预测");
    let zoom_rate = 1.1f64.ln() / 0.1;
    let expected_scale = 1.1 * (zoom_rate * 0.2).exp();
    assert!(
        (plan.predicted_scale - expected_scale).abs() < 1e-9,
        "预测缩放 {} 应接近 {expected_scale}",
        plan.predicted_scale
    );
    assert!(plan.predicted_scale > 1.1);
    assert!(plan.speed_px_per_s < 1e-6, "中心未动，速度为零");
    assert_eq!(plan.direction, [0.0, 0.0]);

    // 缩小预测：predicted_scale 小于当前
    let mut shrink = ViewportPredictor::new(200.0, 4.0).expect("预测器");
    let mut camera = camera_at(0.0, 0.0, 1.0);
    shrink.observe(&camera, base);
    camera.set_scale(0.9).expect("缩小");
    let plan = shrink
        .observe(&camera, base + Duration::from_millis(100))
        .expect("缩小");
    assert!(plan.predicted_scale < 0.9);

    // horizon = 0：预测中心为当前位置，提前量为 0
    let mut zero = ViewportPredictor::new(0.0, 4.0).expect("预测器");
    let mut camera = camera_at(0.0, 0.0, 1.0);
    zero.observe(&camera, base);
    camera.set_center(50.0, 0.0).expect("移动");
    let plan = zero
        .observe(&camera, base + Duration::from_millis(100))
        .expect("移动");
    assert!((plan.predicted_center[0] - 50.0).abs() < 1e-9);
    assert_eq!(plan.lead_world, 0.0);
    assert!((plan.predicted_scale - 1.0).abs() < 1e-9);
    assert!((plan.speed_px_per_s - 500.0).abs() < 1e-6);

    // reset 后首个采样返回 None
    zero.reset();
    assert_eq!(zero.velocity(), [0.0, 0.0]);
    assert!(!zero.is_moving());
    assert_eq!(
        zero.observe(&camera, base + Duration::from_millis(200)),
        None
    );

    // 默认预测器
    let defaulted = ViewportPredictor::default();
    assert_eq!(defaulted.horizon_ms(), 200.0);
    assert_eq!(defaulted.min_speed_px(), 4.0);

    // 参数校验
    for (horizon, min_speed) in [
        (-1.0, 4.0),
        (5001.0, 4.0),
        (f64::NAN, 4.0),
        (200.0, -1.0),
        (200.0, f64::NAN),
    ] {
        assert!(
            matches!(
                ViewportPredictor::new(horizon, min_speed),
                Err(HgisError::InvalidInput(_))
            ),
            "应拒绝参数 {horizon}, {min_speed}"
        );
    }
}

fn wait_until<F: FnMut() -> bool>(timeout: Duration, mut condition: F) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        thread::sleep(Duration::from_millis(1));
    }
    condition()
}

#[test]
fn prefetch_queue_runs_jobs_and_drops_stale_results() {
    // 参数校验
    for (workers, capacity) in [(0, 4), (9, 4), (2, 0), (2, 4097)] {
        assert!(
            matches!(
                PrefetchQueue::<u64>::new(workers, capacity),
                Err(HgisError::InvalidInput(_))
            ),
            "应拒绝参数 {workers}, {capacity}"
        );
    }

    // 并行执行并取回结果
    let queue = PrefetchQueue::<u64>::new(2, 8).expect("预取队列");
    assert_eq!(queue.capacity(), 8);
    for key in 0..8u64 {
        assert!(queue.submit(key, 1, move || key * 10 + 1));
    }
    let mut collected = Vec::new();
    let ok = wait_until(Duration::from_secs(5), || {
        collected.extend(queue.drain());
        collected.len() >= 8
    });
    assert!(ok, "应在超时内收齐 8 个结果，实际 {}", collected.len());
    collected.sort_by_key(|result| result.key);
    for (key, result) in collected.iter().enumerate() {
        assert_eq!(result.key, key as u64);
        assert_eq!(result.generation, 1);
        assert_eq!(result.value, key as u64 * 10 + 1);
    }
    let stats = queue.stats();
    assert_eq!(stats.submitted, 8);
    assert_eq!(stats.completed, 8);
    assert_eq!(stats.pending, 0);
    assert_eq!(stats.inflight, 0);
    assert_eq!(stats.dropped, 0);
    assert_eq!(stats.rejected, 0);
    assert_eq!(stats.cancelled, 0);
    assert!(queue.try_recv().is_none());
    assert!(format!("{queue:?}").contains("PrefetchQueue"));

    // 有界队列：队列满拒绝提交
    let queue = PrefetchQueue::<u32>::new(1, 1).expect("预取队列");
    let (tx, rx) = mpsc::channel::<()>();
    assert!(queue.submit(1, 1, move || {
        let _ = rx.recv();
        1u32
    }));
    assert!(
        wait_until(Duration::from_secs(5), || queue.inflight() == 1),
        "第一个任务应进入执行"
    );
    assert!(queue.submit(2, 1, || 2u32), "第二个任务进入排队");
    assert_eq!(queue.pending(), 1);
    assert!(!queue.submit(3, 1, || 3u32), "队列已满应拒绝");
    assert_eq!(queue.stats().rejected, 1);
    tx.send(()).expect("释放阻塞任务");
    let mut values = Vec::new();
    let ok = wait_until(Duration::from_secs(5), || {
        values.extend(queue.drain().into_iter().map(|result| result.value));
        values.len() >= 2
    });
    assert!(ok, "应取回 2 个结果");
    values.sort_unstable();
    assert_eq!(values, vec![1, 2]);

    // 代次取消：过期结果被丢弃，过期提交被拒绝
    let queue = PrefetchQueue::<u64>::new(1, 4).expect("预取队列");
    assert!(queue.submit(1, 1, || 11u64));
    assert!(
        wait_until(Duration::from_secs(5), || {
            let stats = queue.stats();
            stats.pending == 0 && stats.inflight == 0
        }),
        "任务应执行完成"
    );
    queue.cancel_before(2);
    assert_eq!(queue.min_generation(), 2);
    let stats = queue.stats();
    assert_eq!(stats.dropped, 1, "过期结果被丢弃");
    assert!(queue.try_recv().is_none());
    assert!(!queue.submit(2, 1, || 22u64), "旧代次提交被拒绝");
    assert_eq!(queue.stats().rejected, 1);
    assert!(queue.submit(2, 2, || 22u64));
    let mut result = None;
    assert!(wait_until(Duration::from_secs(5), || {
        if let Some(value) = queue.try_recv() {
            result = Some(value);
        }
        result.is_some()
    }));
    let result = result.expect("应收到新代次结果");
    assert_eq!(result.key, 2);
    assert_eq!(result.generation, 2);
    assert_eq!(result.value, 22);
    assert_eq!(queue.stats().completed, 1);
    // 取消更小或相等的代次是空操作
    queue.cancel_before(2);
    queue.cancel_before(1);
    assert_eq!(queue.min_generation(), 2);

    // 排队中的旧代次任务被跳过
    let queue = PrefetchQueue::<u64>::new(1, 4).expect("预取队列");
    let (tx, rx) = mpsc::channel::<()>();
    assert!(queue.submit(1, 2, move || {
        let _ = rx.recv();
        1u64
    }));
    assert!(wait_until(Duration::from_secs(5), || queue.inflight() == 1));
    assert!(queue.submit(2, 1, || 2u64), "旧代次排队任务提交成功");
    assert!(queue.submit(3, 2, || 3u64));
    queue.cancel_before(2);
    let stats = queue.stats();
    assert_eq!(stats.cancelled, 1, "排队中的旧代次任务应被跳过");
    assert_eq!(stats.pending, 1);
    tx.send(()).expect("释放阻塞任务");
    let mut values = Vec::new();
    let ok = wait_until(Duration::from_secs(5), || {
        values.extend(queue.drain().into_iter().map(|result| result.value));
        values.len() >= 2
    });
    assert!(ok);
    values.sort_unstable();
    assert_eq!(values, vec![1, 3], "旧代次任务 2 不应产出结果");

    // 结果队列溢出：超出上限的结果被丢弃
    let queue = PrefetchQueue::<u64>::new(1, 1).expect("预取队列");
    let mut accepted = 0u64;
    let mut next_key = 0u64;
    let deadline = Instant::now() + Duration::from_secs(10);
    while accepted < 24 && Instant::now() < deadline {
        if queue.submit(next_key, 1, move || next_key) {
            accepted += 1;
        }
        next_key += 1;
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(accepted, 24);
    assert!(wait_until(Duration::from_secs(5), || {
        let stats = queue.stats();
        stats.pending == 0 && stats.inflight == 0
    }));
    let stats = queue.stats();
    assert!(
        stats.dropped >= 8,
        "结果队列上限 16，至少丢弃 8 个: {stats:?}"
    );
    assert_eq!(queue.drain().len(), 16);
}

#[test]
fn hud_snapshot_format_and_vram_tracker() {
    let defaulted = HudSnapshot::default();
    assert_eq!(defaulted.mode, RenderMode::OnDemand);
    assert!(defaulted.idle);
    assert_eq!(defaulted.vram_budget_bytes, DEFAULT_VRAM_BUDGET);
    assert_eq!(defaulted.total_vram_bytes(), 0);
    assert_eq!(defaulted.vram_used_ratio(), 0.0);
    assert_eq!(defaulted.target_frame_ms, DEFAULT_TARGET_FRAME_MS);
    assert_eq!(defaulted.cpu_budget_ms, DEFAULT_CPU_BUDGET_MS);
    let text = defaulted.format_text();
    assert_eq!(text.lines().count(), 11, "HUD 文本应有 11 行:\n{text}");
    for expected in [
        "模式: 按需 · 空闲",
        "FPS: 0.0 | 平均 0.0 | 最小 0.0 | 最大 0.0",
        "帧时间: 0.00 ms | 间隔: 0.00 ms",
        "帧数: 渲染 0 / 跳过 0 / 呈现 0 | 重绘原因: 无",
        "批次: 0 | draw calls: 0",
        "栅格: 瓦片 0 | draw calls 0 | GPU 0 B | CPU 缓存 0 B",
        "LOD: 瓦片 0 | 待构建 0 | 回退 0 | 内存 0 B",
        "文字: 字形 0 | 图集 0 B (0.0%)",
        "显存: 0 B / 256.0 MiB (0.0%) | 缓冲 0 B 纹理 0 B 图集 0 B 其他 0 B",
        "预取: 待处理 0 (执行 0) | 提交 0 完成 0 丢弃 0 拒绝 0 取消 0",
        "调度: 正常 | 超预算帧 0 | 降级 0 次 / 恢复 0 次",
    ] {
        assert!(text.contains(expected), "缺少「{expected}」:\n{text}");
    }

    // 完整填充后的格式化
    let snapshot = HudSnapshot {
        mode: RenderMode::Continuous,
        idle: false,
        fps_instant: 60.0,
        fps_average: 59.8,
        fps_min: 58.2,
        fps_max: 60.4,
        frame_time_ms: 1.23,
        frame_interval_ms: 16.67,
        frames_rendered: 12,
        frames_skipped: 345,
        frames_presented: 12,
        dirty_reasons: DirtyFlags::CAMERA | DirtyFlags::LAYERS,
        batches: 8,
        draw_calls: 24,
        primitives: crate::scene::PrimitiveCounts {
            polygon_vertices: 30,
            round_joins: 12,
            joins: 5,
            segments: 20,
            points: 10,
        },
        raster_tiles: 4,
        raster_draw_calls: 4,
        raster_gpu_bytes: 12 * 1024 * 1024,
        raster_cpu_cache_bytes: 3 * 1024 * 1024,
        lod_tiles: 6,
        lod_pending: 1,
        lod_fallbacks: 2,
        lod_memory_bytes: 3 * 1024 * 1024,
        glyph_count: 128,
        glyph_atlas_bytes: 1024 * 1024,
        glyph_used_ratio: 0.125,
        vram: VramUsage {
            buffers_bytes: 8 * 1024 * 1024,
            textures_bytes: 16 * 1024 * 1024,
            glyph_atlas_bytes: 1024 * 1024,
            other_bytes: 0,
        },
        vram_budget_bytes: 256 * 1024 * 1024,
        prefetch: PrefetchStats {
            submitted: 10,
            completed: 8,
            dropped: 2,
            rejected: 0,
            cancelled: 1,
            pending: 0,
            inflight: 0,
        },
        degrade: DegradeAction::ReducePrefetch,
        over_budget_frames: 3,
        degrade_events: 2,
        recover_events: 1,
        ..HudSnapshot::default()
    };
    assert_eq!(snapshot.total_vram_bytes(), 25 * 1024 * 1024);
    assert!((snapshot.vram_used_ratio() - 25.0 / 256.0).abs() < 1e-6);
    let text = snapshot.format_text();
    for expected in [
        "模式: 连续",
        "FPS: 60.0 | 平均 59.8 | 最小 58.2 | 最大 60.4",
        "帧时间: 1.23 ms | 间隔: 16.67 ms | 预算: 16.67 ms (CPU 8.00 ms)",
        "帧数: 渲染 12 / 跳过 345 / 呈现 12 | 重绘原因: 相机+图层",
        "批次: 8 | draw calls: 24 | 图元: 点 10 线 20 连接 12/5 面顶点 30",
        "栅格: 瓦片 4 | draw calls 4 | GPU 12.0 MiB | CPU 缓存 3.0 MiB",
        "LOD: 瓦片 6 | 待构建 1 | 回退 2 | 内存 3.0 MiB",
        "文字: 字形 128 | 图集 1.0 MiB (12.5%)",
        "显存: 25.0 MiB / 256.0 MiB (9.8%) | 缓冲 8.0 MiB 纹理 16.0 MiB 图集 1.0 MiB 其他 0 B",
        "预取: 待处理 0 (执行 0) | 提交 10 完成 8 丢弃 2 拒绝 0 取消 1",
        "调度: 减少预取 | 超预算帧 3 | 降级 2 次 / 恢复 1 次",
    ] {
        assert!(text.contains(expected), "缺少「{expected}」:\n{text}");
    }
    let on_demand_rendering = HudSnapshot {
        idle: false,
        ..HudSnapshot::default()
    };
    assert!(
        on_demand_rendering
            .format_text()
            .starts_with("模式: 按需 · 渲染中")
    );

    // 字节格式化边界
    assert_eq!(format_bytes(0), "0 B");
    assert_eq!(format_bytes(1023), "1023 B");
    assert_eq!(format_bytes(1024), "1.0 KiB");
    assert_eq!(format_bytes(1536), "1.5 KiB");
    assert_eq!(format_bytes(1024 * 1024), "1.0 MiB");
    assert_eq!(format_bytes(3 * 1024 * 1024 / 2), "1.5 MiB");
    assert_eq!(format_bytes(1024 * 1024 * 1024), "1.00 GiB");
    assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GiB");

    // 显存追踪器
    let tracker = VramTracker::default();
    assert_eq!(tracker.budget(), DEFAULT_VRAM_BUDGET);
    assert_eq!(tracker.total(), 0);
    assert!(!tracker.over_budget());
    assert_eq!(tracker.used_ratio(), 0.0);

    let mut tracker = VramTracker::new(1024 * 1024);
    tracker.set(VramCategory::Buffers, 512 * 1024);
    tracker.set(VramCategory::Textures, 512 * 1024);
    tracker.set(VramCategory::GlyphAtlas, 256 * 1024);
    assert_eq!(tracker.total(), 1280 * 1024);
    assert!(tracker.over_budget());
    assert!((tracker.used_ratio() - 1.25).abs() < 1e-6);
    tracker.set(VramCategory::Other, 1024);
    assert_eq!(tracker.usage().get(VramCategory::Other), 1024);
    tracker.set_budget(2 * 1024 * 1024);
    assert!(!tracker.over_budget());
    assert!((tracker.used_ratio() - (1281.0 * 1024.0) / (2.0 * 1024.0 * 1024.0)).abs() < 1e-6);
    // 预算为 0 视为不限制
    tracker.set_budget(0);
    assert!(!tracker.over_budget());
    assert_eq!(tracker.used_ratio(), 0.0);

    // 用量合计与饱和加法
    let usage = VramUsage {
        buffers_bytes: 1,
        textures_bytes: 2,
        glyph_atlas_bytes: 3,
        other_bytes: 4,
    };
    assert_eq!(usage.total(), 10);
    let mut sum = usage;
    sum.add(&VramUsage {
        buffers_bytes: usize::MAX,
        textures_bytes: 0,
        glyph_atlas_bytes: 0,
        other_bytes: 0,
    });
    assert_eq!(sum.buffers_bytes, usize::MAX);
    assert_eq!(sum.total(), usize::MAX);
    assert_eq!(VramCategory::ALL.len(), 4);
    for (index, category) in VramCategory::ALL.into_iter().enumerate() {
        assert_eq!(usage.get(category), index + 1);
        assert!(!category.label().is_empty());
    }
    let mut set = VramUsage::default();
    for category in VramCategory::ALL {
        set.set(category, 7);
        assert_eq!(set.get(category), 7);
    }
    assert_eq!(set.total(), 28);

    // 默认注入输入为零
    let inputs = HudInputs::default();
    assert_eq!(inputs.raster_tiles, 0);
    assert_eq!(inputs.lod_tiles, 0);
    assert_eq!(inputs.glyph_count, 0);
    assert_eq!(inputs.extra_vram.total(), 0);
    assert_eq!(inputs.vram_budget_bytes, 0);
    assert_eq!(inputs.prefetch, PrefetchStats::default());
}

#[test]
fn scheduler_prefetch_pending_and_camera_prediction() {
    let base = Instant::now();
    // 静止阈值 600px/s：移动 1000px/s 时预测，单次静止平滑到 500px/s 后返回 None
    let config = SchedulerConfig::default().with_min_motion_px_per_s(600.0);
    let mut scheduler = RenderScheduler::new(config).expect("调度器");
    assert!(scheduler.last_prefetch_plan().is_none());
    assert_eq!(scheduler.prefetch_pending(), 0);

    // 有待接入的后台结果：即使无脏也渲染，原因为资源
    scheduler.set_prefetch_pending(2);
    assert_eq!(scheduler.prefetch_pending(), 2);
    assert!(scheduler.is_dirty());
    assert!(scheduler.needs_frame() && !scheduler.is_idle());
    let decision = scheduler.begin_frame(base);
    assert_eq!(decision.reasons(), DirtyFlags::RESOURCE);
    scheduler.end_frame(FrameOutcome::default());
    // 结果尚未接入（pending 仍为 2）：继续触发渲染
    let decision = scheduler.begin_frame(base + Duration::from_millis(16));
    assert_eq!(decision.reasons(), DirtyFlags::RESOURCE);
    scheduler.end_frame(FrameOutcome::default());
    assert_eq!(scheduler.stats().frames_rendered, 2);
    // 接入后清零：恢复空闲
    scheduler.set_prefetch_pending(0);
    assert!(!scheduler.needs_frame());
    assert!(
        scheduler
            .begin_frame(base + Duration::from_millis(32))
            .is_skip()
    );

    // 相机运动观测：预测到移动时标记相机脏
    let mut camera = camera_at(0.0, 0.0, 1.0);
    assert_eq!(scheduler.observe_camera(&camera, base), None);
    assert!(!scheduler.is_dirty());
    camera.set_center(100.0, 0.0).expect("移动");
    let plan = scheduler
        .observe_camera(&camera, base + Duration::from_millis(100))
        .expect("应预测到移动");
    assert!(plan.direction[0] > 0.99);
    assert!(scheduler.dirty().contains_reason(DirtyReason::Camera));
    assert!(scheduler.last_prefetch_plan().is_some());
    let decision = scheduler.begin_frame(base + Duration::from_millis(116));
    assert_eq!(decision.reasons(), DirtyFlags::CAMERA);
    scheduler.end_frame(FrameOutcome::default());

    // 静止：不返回预测也不标脏
    assert_eq!(
        scheduler.observe_camera(&camera, base + Duration::from_millis(216)),
        None
    );
    assert!(!scheduler.is_dirty());
    assert!(scheduler.last_prefetch_plan().is_none());

    // 重置运动状态
    scheduler.reset_motion();
    assert!(scheduler.last_prefetch_plan().is_none());
    assert_eq!(
        scheduler.observe_camera(&camera, base + Duration::from_millis(300)),
        None
    );

    // 统计与重置
    let stats = scheduler.stats();
    assert_eq!(stats.mode, RenderMode::OnDemand);
    assert_eq!(stats.frames_rendered, 3);
    assert!(stats.frames_skipped >= 1);
    assert_eq!(stats.last_reasons, DirtyFlags::CAMERA);
    assert!(stats.idle);
    scheduler.reset();
    let stats = scheduler.stats();
    assert_eq!(stats.frames_rendered, 0);
    assert_eq!(stats.frames_skipped, 0);
    assert_eq!(stats.degrade, DegradeAction::None);
    assert!(scheduler.last_render_at().is_none());
    assert!(scheduler.is_idle());
}
