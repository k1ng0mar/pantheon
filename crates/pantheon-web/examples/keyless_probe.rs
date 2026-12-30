use pantheon_web::websearch::{build_provider, SearchOptions};

// throwaway probe: does each keyless web-search provider actually return
// results right now? run: cargo run -p pantheon-web --example keyless_probe
fn main() {
    let ids = [
        "exa_free",
        "parallel_free",
        "firecrawl_free",
        "keenable_free",
        "marginalia",
    ];
    let query = "open source web search";
    for id in ids {
        let opts = SearchOptions {
            max_results: 3,
            ..Default::default()
        };
        match build_provider(id, None, None) {
            Ok(p) => match p.search(query, &opts) {
                Ok(res) => {
                    let first = res.first().map(|r| r.url.clone()).unwrap_or_default();
                    println!("{id:16} OK {} results | first: {}", res.len(), first);
                }
                Err(e) => println!("{id:16} FAIL {e:?}"),
            },
            Err(e) => println!("{id:16} BUILD-FAIL {e}"),
        }
    }
}
