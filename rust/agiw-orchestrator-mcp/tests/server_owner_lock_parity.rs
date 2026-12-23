#[path = "server/fixtures.rs"]
mod fixtures;
#[path = "server/control.rs"]
mod owner_cases;
pub mod suite_oracle;

mod control {
    use super::fixtures::{oracle, Temp};
    use super::owner_cases::{request, run};
    use super::suite_oracle::{corpus, python_version};

    #[test]
    // server.py: def router_unload_guard(*, lock_path=None, route_read=None, install_read=None)
    fn route_and_owner_lock() {
        python_version::require_python();
        let (mut rng, n) = corpus(128);
        let home = Temp::new();
        let cases = (0..n + 32)
            .map(|index| request(&mut rng, index, &home.0))
            .collect::<Vec<_>>();
        let expected = oracle(include_str!("server_control.pyfragment"), &home.0, &cases);
        for (index, (case, result)) in cases.iter().zip(expected).enumerate() {
            assert_eq!(run(&home.0, case, || {}), result, "case {index}: {case:?}");
        }
    }
}
