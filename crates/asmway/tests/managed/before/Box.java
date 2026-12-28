package demo;

public class Box {
    static long total;

    static void add(int[] values) {
        for (int i = 0; i < values.length; i++) {
            total += values[i];
        }
    }
}
