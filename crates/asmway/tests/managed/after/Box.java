package demo;

public class Box {
    static long total;

    static void add(int[] values) {
        java.util.List<Object> seen = new java.util.ArrayList<>();
        for (int i = 0; i < values.length; i++) {
            seen.add(values[i]);
            total += values[i];
        }
    }
}
