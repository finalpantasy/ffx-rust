# re32

Read-only tools for 32-bit x86 PE files (exe or dll). No game data in this directory.

    dis32 EXE VA LEN          disassemble LEN bytes at VA (hex); call/jmp targets get a name
    callers32 EXE ADDR...     direct call/jmp sites to each address, with the containing function
    xref32 EXE LO HI          instructions whose absolute address operand or immediate is in [LO, HI]
    xstr32 [-i] [--hex] EXE TEXT  functions and data pointers that reference a string containing TEXT (ASCII, UTF-16; -i ignores case; --hex raw bytes e.g. Shift-JIS)
    vtab32 EXE [NAME]         MSVC RTTI class and vtable map (complete object locators)

Names and function bounds come from an optional index TSV (`address<TAB>name<TAB>size...`, hex
address, header line first), given by `--index FILE`, the `RE32_INDEX` variable, or found at
`<dir of the tool>/../corpus/<exe stem, lowercase>/index.tsv`. Without an index the tools sweep
every executable section linearly and name nothing.

xstr32 notes: it scans every non-code section, so strings in `.rdata`/`.data` are found in FFX.exe and in DLLs.
`-i` ignores ASCII case (UTF-16 text is stored upper case in some strings), `--hex` takes raw bytes for
Shift-JIS or UTF-8 text. A string with no code reference usually sits in a pointer table: those 32-bit pointers
(into the string, so shared suffixes count) are listed as `data pointer` lines with the table address.
