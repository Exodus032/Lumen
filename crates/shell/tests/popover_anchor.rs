//! A popover's implicit anchor is the button that opened it.

mod support;

use support::Page;

#[test]
fn popovers_are_placed_at_their_invoker() {
    let page = Page::open(
        r#"<!doctype html><style>body{margin:0}
button{position:absolute;top:100px;width:80px;height:20px;padding:0;border:0}
[popover]{margin:0;border:0;padding:0;width:60px;height:30px;inset:auto;position-area:bottom right}
</style><button id=a popovertarget=p style="left:100px"></button>
<button id=b commandfor=p command=toggle-popover style="left:300px"></button><div id=p popover></div>"#,
    );
    let place = |open: &str| {
        page.eval(&format!(
            "(()=>{{{open};const r=document.getElementById('p').getBoundingClientRect();p.hidePopover();return r.x+','+r.y}})()"
        ))
    };
    assert_eq!(place("a.click()"), "180,120");
    assert_eq!(place("b.click()"), "380,120");
    assert_eq!(place("p.showPopover({source: a})"), "180,120");
    page.close();
}
