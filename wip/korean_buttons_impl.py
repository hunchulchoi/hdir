def sub(p,old,new):
    s=open(p).read(); assert s.count(old)==1,(old,s.count(old)); open(p,'w').write(s.replace(old,new))
d='src/dialog.rs'
sub(d,'''    /// Choice letter shortcuts pick the FIRST option whose first character
    /// matches case-insensitively; later options sharing that letter (e.g.
    /// "Overwrite all" after "Overwrite") are only reachable via Left/Right/Tab.''','''    /// Choice letter shortcuts pick the FIRST option whose letter matches
    /// case-insensitively; later options sharing that letter (e.g.
    /// "Overwrite all" after "Overwrite") are only reachable via Left/Right/Tab.
    /// The letter is the label's first character, or the one it ends with in
    /// brackets (see [`shortcut`]).''')
sub(d,'''                        let hit = options.iter().position(|o| {
                            o.chars()
                                .next()
                                .is_some_and(|f| f.to_lowercase().eq(c.to_lowercase()))
                        });''','''                        let named = options.iter().any(|o| bracketed(o).is_some());
                        let hit = options.iter().position(|o| {
                            shortcut(o, named)
                                .is_some_and(|f| f.to_lowercase().eq(c.to_lowercase()))
                        });''')
sub(d,'''fn byte_index(s: &str, chars: usize) -> usize {''','''/// The letter a label ends with in brackets: `덮어쓰기(o)`.
fn bracketed(label: &str) -> Option<char> {
    let mut end = label.strip_suffix(')')?.chars().rev();
    let letter = end.next().filter(char::is_ascii_alphabetic)?;
    (end.next() == Some('(')).then_some(letter)
}

/// The letter that picks a button. Where the labels name their letters
/// (`named`), one without has only an ASCII first character: a Hangul one is
/// not a key.
fn shortcut(label: &str, named: bool) -> Option<char> {
    bracketed(label).or_else(|| label.chars().next().filter(|c| !named || c.is_ascii()))
}

fn byte_index(s: &str, chars: usize) -> usize {''')
a='src/app.rs'
sub(a,'''        ["Skip", "Skip all", "Cancel", "Overwrite", "Overwrite all"]
            .map(String::from)
            .to_vec(),
        0,
    )
    .no_wrap()''','''        // (the Korean ones name their letter: it is not their first character)
        [
            crate::i18n::t("건너뛰기(s)", "Skip"),
            crate::i18n::t("모두 건너뛰기", "Skip all"),
            crate::i18n::t("취소(c)", "Cancel"),
            crate::i18n::t("덮어쓰기(o)", "Overwrite"),
            crate::i18n::t("모두 덮어쓰기", "Overwrite all"),
        ]
        .map(String::from)
        .to_vec(),
        0,
    )
    .no_wrap()''')
sub(a,'crate::i18n::t("Esc: 나중에 답하기", "Esc: answer later")','crate::i18n::t("나중에 답하기(Esc)", "Esc: answer later")')
r='README.md'
sub(r,'선택지는 `건너뛰기 · 모두 건너뛰기 · 취소 · 덮어쓰기 · 모두 덮어쓰기` 순서로','선택지는 `건너뛰기(s) · 모두 건너뛰기 · 취소(c) · 덮어쓰기(o) · 모두 덮어쓰기`(영어 화면은 `Skip · Skip all · Cancel · Overwrite · Overwrite all`, 글자 키는 같음) 순서로')
sub(r,'Esc는 `나중에 답하기`입니다.','Esc는 `나중에 답하기`이며 질문 창에도 `나중에 답하기(Esc)`로 적혀 있습니다.')
