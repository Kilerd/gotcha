use gotcha::api;

#[api(security = "bearerAuth", security = "apiKey")]
async fn handler() -> String {
    "ok".into()
}

fn main() {}
