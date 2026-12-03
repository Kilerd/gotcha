use gotcha::api;

#[api(security("oauth2" = ["read:items", "write:items"], "oauth2" = ["write:items", "read:items"]))]
async fn handler() -> String {
    String::new()
}

fn main() {}
