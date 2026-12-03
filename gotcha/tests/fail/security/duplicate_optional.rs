use gotcha::api;

#[api(security(optional, optional))]
async fn handler() -> String {
    String::new()
}

fn main() {}
