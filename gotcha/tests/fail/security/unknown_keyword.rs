use gotcha::api;

#[api(security(anonymous))]
async fn handler() -> String {
    String::new()
}

fn main() {}
