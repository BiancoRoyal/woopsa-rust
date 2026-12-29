//! The example `woodworking` works off its job orders without any difference.

#[path = "../examples/woodworking/main.rs"]
mod woodworking;

#[tokio::test(flavor = "multi_thread")]
async fn every_job_order_is_worked_off() {
    if let Err(error) = woodworking::run().await {
        panic!("{error}");
    }
}
