use gotcha::api;

#[api(security("oauth2" = [""]))]
async fn handler() -> String {
    "ok".into()
}

fn main() {}
