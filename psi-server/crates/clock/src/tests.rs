use super::*;

fn guard() -> Guard {
    let Config { clock: settings } =
        toml::from_str(include_str!("../../../config/default.toml")).unwrap();
    Guard {
        settings,
        chronyc: PathBuf::from("/fixture/chronyc"),
        chrony_host: "127.0.0.1".to_owned(),
        hold_file: None,
        sample: Mutex::new(Sample {
            at: Time::now(),
            state: State::Starting,
            consecutive: 0,
            evidence: Evidence::default(),
        }),
    }
}

fn advance(initial: Time, step: f64, elapsed: u64) -> Time {
    Time {
        monotonic: initial.monotonic + Duration::from_millis(elapsed),
        wall: initial.wall + seconds(elapsed) + step,
    }
}

#[test]
fn blocks_wall_clock_steps_and_expired_samples_until_three_clean_samples() {
    for step in [-2.5, 2.5] {
        let clock = guard();
        let start = clock.sample.lock().unwrap().at;
        assert!(!clock.health(start).healthy);
        for tick in 1..=3 {
            let now = advance(start, 0.0, tick * 2000);
            clock.observe(now, now, State::Healthy, Evidence::default());
            assert_eq!(clock.health(now).healthy, tick == 3);
        }
        let jumped = advance(start, step, 6100);
        assert!(!clock.health(jumped).healthy);
        let mut now = advance(start, step, 8000);
        clock.observe(now, now, State::Healthy, Evidence::default());
        assert!(!clock.health(now).healthy);
        for tick in 5..=7 {
            now = advance(start, step, tick * 2000);
            clock.observe(now, now, State::Healthy, Evidence::default());
            assert_eq!(clock.health(now).healthy, tick == 7);
        }
        assert!(!clock.health(advance(now, 0.0, 7500)).healthy);
    }
}

#[test]
fn warns_healthy_process_without_reopening_an_unhealthy_process_at_the_same_offset() {
    let clock = guard();
    let start = clock.sample.lock().unwrap().at;
    for tick in 1..=3 {
        let now = advance(start, 0.0, tick * 2000);
        clock.observe(now, now, State::Healthy, Evidence::default());
    }
    let evidence = Evidence {
        database_bound: Some(0.2),
        ..Evidence::default()
    };
    let now = advance(start, 0.0, 8000);
    clock.observe(now, now, State::Healthy, evidence);
    assert!(clock.health(now).warning && clock.health(now).healthy);
    let now = advance(start, 0.0, 10000);
    clock.observe(now, now, State::DatabaseSkew, evidence);
    assert!(!clock.health(now).healthy);
    for tick in 6..=10 {
        let now = advance(start, 0.0, tick * 2000);
        clock.observe(now, now, State::Healthy, evidence);
        assert!(clock.health(now).warning && !clock.health(now).healthy);
    }
}
