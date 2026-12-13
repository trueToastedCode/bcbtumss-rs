// Ghidra headless script: decompile the (Thumb) functions containing the given addresses.
// Args: <out.md> <addr> [addr ...]   (addresses that are literal-pool words are mapped to their
// referencing code automatically via references)
//@category bcbtums
import ghidra.app.script.GhidraScript;
import ghidra.app.cmd.disassemble.DisassembleCommand;
import ghidra.app.decompiler.*;
import ghidra.program.model.address.*;
import ghidra.program.model.lang.*;
import ghidra.program.model.listing.*;
import ghidra.program.model.symbol.*;
import java.io.*;
import java.math.BigInteger;
import java.util.*;

public class DecompileAt extends GhidraScript {
    Address A(long a) { return currentProgram.getAddressFactory().getDefaultAddressSpace().getAddress(a); }

    Function funcFor(Address a) throws Exception {
        Function f = getFunctionContaining(a);
        if (f != null) return f;
        // walk back to a PUSH {.., lr} (Thumb 0xB5xx) within 0x400 bytes and create a function there
        Register tmode = currentProgram.getRegister("TMode");
        ProgramContext ctx = currentProgram.getProgramContext();
        for (long o = a.getOffset() & ~1L; o > a.getOffset() - 0x400; o -= 2) {
            int h = (getByte(A(o)) & 0xff) | ((getByte(A(o + 1)) & 0xff) << 8);
            if ((h & 0xFF00) == 0xB500) {
                try { ctx.setValue(tmode, A(o), A(o + 1), BigInteger.ONE); } catch (Exception e) { clearListing(A(o), A(o + 0x40)); ctx.setValue(tmode, A(o), A(o + 1), BigInteger.ONE); }
                new DisassembleCommand(A(o), null, true).applyTo(currentProgram, monitor);
                createFunction(A(o), null);
                f = getFunctionContaining(a);
                if (f != null) return f;
            }
        }
        return null;
    }

    public void run() throws Exception {
        String[] args = getScriptArgs();
        PrintWriter out = new PrintWriter(new FileWriter(args[0]));
        DecompInterface ifc = new DecompInterface();
        ifc.openProgram(currentProgram);
        Set<Function> done = new LinkedHashSet<>();
        for (int i = 1; i < args.length; i++) {
            Address a = A(Long.decode(args[i]));
            List<Address> sites = new ArrayList<>();
            sites.add(a);
            for (Reference r : getReferencesTo(a)) sites.add(r.getFromAddress()); // literal pool -> LDR sites
            for (Address s : sites) {
                Function f = funcFor(s);
                out.printf("## 0x%s -> %s%n%n", s, f == null ? "(no function)" : f.getName() + " @0x" + f.getEntryPoint());
                if (f == null || done.contains(f)) { out.println(f == null ? "" : "(already printed)\n"); continue; }
                done.add(f);
                DecompileResults r = ifc.decompileFunction(f, 60, monitor);
                String c = (r != null && r.getDecompiledFunction() != null) ? r.getDecompiledFunction().getC() : "// decompile failed";
                out.println("```c\n" + c + "\n```\n");
            }
        }
        out.close();
        println("wrote " + args[0]);
    }
}
