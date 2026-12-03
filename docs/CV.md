# CVs

Job Harness can build a one-page PDF CV from JSON content where every line cites evidence in your workspace. It is optional: any approved PDF works as your primary CV.

See the fictional [example content](../examples/cv/selection.json) and its [PDF](../examples/cv/example.pdf).

```sh
jh cv validate --input content/cv.json
jh cv prepare --content content/cv.json --output output/cv.pdf   # no Typst needed
jh cv build --content content/cv.json --output output/cv.pdf     # needs the typst executable
```

- **validate** checks the JSON shape of a file (path relative to where you run it).
- **prepare** checks approvals and that every cited evidence file exists, then writes the data, the Typst template and a provenance manifest. Use it if your host compiles Typst itself.
- **build** also runs Typst (pinned to 0.15.1) and rejects a result longer than one page.

Neither step changes your configuration or overwrites your primary CV; to use a new PDF, review it and select it in `config/career-ledger.json`. Never regenerate a frozen application packet.

**Layout options:** accent and ink colours, font, font size, margins and section spacing. Prefer shorter content to smaller type.

**Reproducible output.** Builds use only the staged template, data and fonts (built-in fonts or your workspace `fonts/`; system fonts are ignored), with the approval date as the timestamp. The same content, fonts and compiler give the same PDF. Font limits: 100 files, 16 MiB each, 32 MiB total. Your text is passed as JSON, never pasted into Typst source.

**Approval is not verification.** Approval means you authorised the wording; it does not prove the claim. Read the cited evidence and the rendered PDF before using it in an application.
