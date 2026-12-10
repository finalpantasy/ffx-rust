# re32

Read-only tools for 32-bit x86 PE files (exe or dll). No game data in this directory.

    dis32 EXE VA LEN          disassemble LEN bytes at VA (hex); call/jmp targets get a name
    callers32 EXE ADDR...     direct call/jmp sites to each address, with the containing function
    xref32 EXE LO HI          instructions whose absolute address operand or immediate is in [LO, HI]
    xstr32 EXE TEXT           functions that reference a string containing TEXT (ASCII or UTF-16)
    vtab32 EXE [NAME]         MSVC RTTI class and vtable map (complete object locators)

Names and function bounds come from an optional index TSV (`address<TAB>name<TAB>size...`, hex
address, header line first), given by `--index FILE`, the `RE32_INDEX` variable, or found at
`<dir of the tool>/../corpus/<exe stem, lowercase>/index.tsv`. Without an index the tools sweep
every executable section linearly and name nothing.
