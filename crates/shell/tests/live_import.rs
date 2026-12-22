#[test]
fn firefox_cookies_survive_the_funnel() {
    let Some(profile) = lumen_import::source::detect_browser("firefox")
        .into_iter()
        .next()
    else {
        return;
    };
    let x =
        lumen_import::source::extract(&profile, &[lumen_import::source::Kind::Cookies]);
    println!("extracted {}", x.cookies.len());
    let cookies: Vec<lumen_net::CookieIn> = x
        .cookies
        .iter()
        .map(|c| lumen_net::CookieIn {
            domain: c.host.trim_start_matches('.').to_owned(),
            domain_suffixed: c.host.starts_with('.'),
            path: c.path.clone(),
            name: c.name.clone(),
            value: c.value.clone(),
            expires: c.expires,
            secure: c.secure,
            http_only: c.http_only,
            same_site: c.same_site,
        })
        .collect();
    let dir = std::env::temp_dir().join("lumen-ff-cookie");
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("c.tsv");
    let _ = std::fs::remove_file(&f);
    let fetcher = lumen_net::NetFetcher::with_cookie_file(f.clone());
    let n = fetcher.import_cookies(&cookies);
    println!("accepted {n}");
    fetcher.save_cookies();
    println!(
        "saved lines {}",
        std::fs::read_to_string(&f).unwrap().lines().count()
    );
    for c in x.cookies.iter().take(3) {
        println!(
            "host={} secure={} {exp:?}",
            c.host,
            c.secure,
            exp = c.expires
        );
    }
}
