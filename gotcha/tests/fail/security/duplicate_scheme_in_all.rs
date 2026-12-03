use gotcha::api;

#[api(security(all("bearerAuth", "bearerAuth" = ["read"])))]
async fn handler() -> String {
    String::new()
}

fn main() {}
