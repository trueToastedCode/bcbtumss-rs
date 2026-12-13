// Ghidra headless script: catalogue the 118 BCM20702 ROM patches.
// Args: <patch_sites.csv> <out.md>
// Image: combined_rom_patch1780.bin (pristine ROM @0x0 + Broadcom patch RAM @0x90000), ARM:LE:32:v5t
// Run via tools\ghidra\run.ps1 (sets a settings dir that avoids a Felix/OSGi cache error).
//@category bcbtums
import ghidra.app.script.GhidraScript;
import ghidra.app.cmd.disassemble.DisassembleCommand;
import ghidra.app.decompiler.*;
import ghidra.program.model.address.*;
import ghidra.program.model.lang.*;
import ghidra.program.model.listing.*;
import ghidra.program.model.mem.*;
import java.io.*;
import java.math.BigInteger;
import java.nio.file.*;
import java.util.*;

public class PatchCatalog extends GhidraScript {
    static final long ROM_END = 0x60000, RAM_LO = 0x90000, RAM_HI = 0x9B000;
    Register tmode;
    ProgramContext ctx;

    int u16(byte[] b, int i) { return (b[i] & 0xff) | ((b[i + 1] & 0xff) << 8); }

    boolean code(long a) { return (a >= 0 && a < ROM_END) || (a >= RAM_LO && a < RAM_HI); }

    Address A(long a) { return currentProgram.getAddressFactory().getDefaultAddressSpace().getAddress(a); }

    /** Force Thumb mode at a, clearing conflicting (ARM-mode) instructions first. */
    void setThumb(Address a, int len) throws Exception {
        try {
            ctx.setValue(tmode, a, a.add(len - 1), BigInteger.ONE);
        } catch (ContextChangeException ex) {
            Instruction in = getInstructionContaining(a);
            Address start = in == null ? a : in.getMinAddress();
            clearListing(start, a.add(len + 64));
            ctx.setValue(tmode, a, a.add(len - 1), BigInteger.ONE);
        }
    }

    void thumbFunc(long a) {
        try {
            Address ad = A(a);
            Function f = getFunctionAt(ad);
            Instruction in = getInstructionAt(ad);
            boolean isThumb = in != null && ctx.getValue(tmode, ad, false) != null
                    && ctx.getValue(tmode, ad, false).intValue() == 1;
            if (f != null && isThumb) return;
            if (f != null) removeFunction(f);
            setThumb(ad, 2);
            new DisassembleCommand(ad, null, true).applyTo(currentProgram, monitor);
            createFunction(ad, null);
        } catch (Exception ex) {
            println(String.format("thumbFunc 0x%x: %s", a, ex));
        }
    }

    String decomp(DecompInterface ifc, Function f, int maxLines) {
        if (f == null) return "// (no function)\n";
        DecompileResults r = ifc.decompileFunction(f, 60, monitor);
        if (r == null || r.getDecompiledFunction() == null) return "// decompile failed: " + (r == null ? "" : r.getErrorMessage()) + "\n";
        String[] lines = r.getDecompiledFunction().getC().split("\n");
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < lines.length && i < maxLines; i++) sb.append(lines[i]).append('\n');
        if (lines.length > maxLines) sb.append("// ... (").append(lines.length - maxLines).append(" more lines)\n");
        return sb.toString();
    }

    String insnAt(long a) {
        Instruction in = getInstructionAt(A(a));
        return in == null ? "?" : in.toString();
    }

    public void run() throws Exception {
        String[] args = getScriptArgs();
        List<String> csv = Files.readAllLines(Paths.get(args[0]));
        PrintWriter out = new PrintWriter(new FileWriter(args[1]));
        Memory mem = currentProgram.getMemory();
        tmode = currentProgram.getRegister("TMode");
        ctx = currentProgram.getProgramContext();

        // 1. Thumb BL (v4T pair) targets from ROM and patch RAM => function starts
        Map<Long, Integer> refs = new TreeMap<>();
        long[][] ranges = {{0, ROM_END}, {RAM_LO, RAM_HI}};
        for (long[] r : ranges) {
            byte[] b = new byte[(int) (r[1] - r[0])];
            mem.getBytes(A(r[0]), b);
            for (int i = 0; i + 4 <= b.length; i += 2) {
                int h1 = u16(b, i), h2 = u16(b, i + 2);
                if ((h1 >> 11) == 0x1E && (h2 >> 11) == 0x1F) {
                    long off = ((long) (h1 & 0x7FF) << 12) | ((h2 & 0x7FF) << 1);
                    if ((off & 0x400000) != 0) off -= 0x800000;
                    long t = r[0] + i + 4 + off;
                    if (code(t)) refs.merge(t, 1, Integer::sum);
                }
            }
        }
        int seeded = 0;
        for (Map.Entry<Long, Integer> e : refs.entrySet()) {
            long t = e.getKey();
            byte[] hb = new byte[2];
            mem.getBytes(A(t), hb);
            boolean push = (u16(hb, 0) & 0xFE00) == 0xB400; // PUSH {...} / PUSH {...,lr}
            if (push || e.getValue() >= 3) {
                if (getFunctionAt(A(t)) == null) { thumbFunc(t); seeded++; }
            }
            if (monitor.isCancelled()) return;
        }
        println("seeded thumb functions: " + seeded + " of " + refs.size() + " BL targets");

        // 2. patch code entry points (always Thumb)
        List<String[]> rows = new ArrayList<>();
        for (String line : csv.subList(1, csv.size())) if (!line.isBlank()) rows.add(line.split(",", -1));
        for (String[] r : rows) if (!r[4].isEmpty()) thumbFunc(Long.decode(r[4]));
        analyzeChanges(currentProgram);

        DecompInterface ifc = new DecompInterface();
        ifc.openProgram(currentProgram);

        out.println("# BCM20702A1 (LMP subver 0x220e) - Broadcom patch 1780: ROM patch catalogue\n");
        out.println("Generated by tools/ghidra/PatchCatalog.java from the pristine ROM dump + Broadcom's patch RAM.");
        out.println("Functions in program: " + currentProgram.getFunctionManager().getFunctionCount() + "\n");
        for (String[] r : rows) {
            int slot = Integer.parseInt(r[0].trim());
            long site = Long.decode(r[1]);
            Address sa = A(site);
            if (getInstructionAt(sa) == null) {
                try { setThumb(sa, 4); new DisassembleCommand(sa, null, true).applyTo(currentProgram, monitor); }
                catch (Exception ex) { }
            }
            Function f = getFunctionContaining(sa);
            out.printf("## slot %d - ROM 0x%05x%n%n", slot, site);
            out.printf("* original bytes `%s` (`%s`) -> patched `%s`%n", r[2], insnAt(site), r[3]);
            if (f != null) out.printf("* in ROM function `%s` @0x%s, %d bytes, offset +0x%x%n", f.getName(), f.getEntryPoint(), f.getBody().getNumAddresses(), site - f.getEntryPoint().getOffset());
            else out.println("* containing ROM function not identified");
            if (!r[4].isEmpty()) out.printf("* patch code @%s, %s bytes%n", r[4], r[5].trim());
            else out.println("* direct instruction replacement (no patch code)");
            out.println("\n<details><summary>ROM function (decompiled)</summary>\n\n```c\n" + decomp(ifc, f, 80) + "```\n</details>\n");
            if (!r[4].isEmpty()) {
                Function pf = getFunctionAt(A(Long.decode(r[4])));
                out.println("```c\n// Broadcom patch code\n" + decomp(ifc, pf, 80) + "```\n");
            }
        }
        out.close();
        println("wrote " + args[1]);
    }
}
