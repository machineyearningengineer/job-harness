# Example CV

![Synthetic one-page CV](example.png)

A fictional one-page CV built from [selection.json](selection.json) ([PDF](example.pdf)). Every summary, role, skill and bullet cites workspace evidence; the JSON keeps wording, layout options and evidence paths apart.

```sh
jh cv validate --input examples/cv/selection.json
jh --root /path/to/private/workspace cv build --content content/selection.json --output output/preview.pdf
```

How it works and what it checks: [docs/CV.md](../../docs/CV.md).
