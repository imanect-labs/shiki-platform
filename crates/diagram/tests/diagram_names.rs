//! 公開の名前をまとめて読み込んでも、標準の名前を隠さない。

use diagram::*;

/// 標準の `Sized`・`Result`・`Option` などを、読み込んだ後でもふつうに使える。
fn length<T: AsRef<str> + ?Sized>(text: &T) -> Result<usize, String> {
    Some(text.as_ref().len()).ok_or_else(|| String::from("空"))
}

#[test]
fn glob_import_keeps_the_standard_names() {
    assert_eq!(length("ab"), Ok(2));
    let options = LayoutOptions::new(Arrangement::Free, 1.0);
    assert_eq!(options.arrangement, Arrangement::Free);
}
