use gotcha::api;

#[api(security("oauth2" = "read:items"))]
async fn handler() -> String {
    "ok".into()
}

fn main() {}
