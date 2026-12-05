# Launch notes

Summary
-------

This has *emphasis*, **strong text**, and ***both***.
It also has ~~superseded text~~ and inline `code` with punctuation.

This paragraph has a soft
line break and a hard\
line break.

> A \* B and A &#42; B.
>
> - Same phrase, same phrase.
>   - Nested item with **a [reference link][release]**.

3. Third item
4. Fourth item

- [x] Reviewed
- [ ] Ready to publish

| Region | Plan | Actual |
| :----- | ---: | :----: |
| Europe |  120 |  110   |
| Asia   |   80 |   92   |

[Inline link](https://example.com/notes "Notes") and [release][release].
Bare URL https://example.com/releases and <https://example.com/status>.
![A &#42; A][diagram]
An unresolved reference stays literal: [label][missing].

Unicode: café, 🦀, and 日本語. The release has a note.[^note]

[^note]: Keep the native citation for this note.

    The note has a second paragraph.

[release]: https://example.com/releases/v1 "Release v1"
[RELEASE]: https://example.com/releases/duplicate "Later definition"
[diagram]: images/launch.png "Launch diagram"
[unused]: https://example.com/archive "Unused reference definition"

The same instructions also appear in code.

```text example
A * in code is literal.
```

    Indented code is literal, too.

---

Inline <span>HTML</span> and block HTML follow.

<details>
<summary>Raw HTML</summary>
</details>
