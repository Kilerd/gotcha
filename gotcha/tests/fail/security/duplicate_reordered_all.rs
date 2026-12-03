use gotcha::api;

#[api(security(all("bearerAuth", "apiKey"), all("apiKey", "bearerAuth")))]
async fn handler() -> String {
    String::new()
}

fn main() {}
