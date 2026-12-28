package demo;

public class U {
    static class Base { static int inherited; }
    static class Sub extends Base {}
    static final int CONSTANT = 3;
    private int written;
    private int never;
    int read;

    private static int dropped(int a) { return a + 1; }
    private static int used(int a) { return a + 2; }

    public static void main(String[] args) {
        U u = new U();
        u.written = CONSTANT;
        u.read = 4;
        Sub.inherited = 1;
        System.out.println(Sub.inherited + u.read);
        dropped(1);
        System.out.println(used(1));
    }
}
