use gotcha::api;

#[api(security(none, "bearerAuth"))]
async fn handler() -> String {
    String::new()
}

fn main() {}
