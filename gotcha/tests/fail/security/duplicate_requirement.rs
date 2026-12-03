use gotcha::api;

#[api(security("bearerAuth", "bearerAuth"))]
async fn handler() -> String {
    "ok".into()
}

fn main() {}
