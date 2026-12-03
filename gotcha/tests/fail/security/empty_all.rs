use gotcha::api;

#[api(security(all()))]
async fn handler() -> String {
    String::new()
}

fn main() {}
