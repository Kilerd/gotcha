use gotcha::api;

#[api(security = "")]
async fn handler() -> String {
    "ok".into()
}

fn main() {}
