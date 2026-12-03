use gotcha::api;

#[api(security = "bearer auth")]
async fn handler() -> String {
    "ok".into()
}

fn main() {}
