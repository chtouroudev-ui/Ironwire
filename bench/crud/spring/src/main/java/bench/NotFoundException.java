package bench;

public class NotFoundException extends RuntimeException {
    public NotFoundException() {
        super("not found", null, false, false); // no stack trace: this is a normal answer
    }
}
