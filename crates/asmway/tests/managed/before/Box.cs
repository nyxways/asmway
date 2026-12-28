namespace Demo;

public static class Box
{
    public static long Total;

    public static void Add(int[] values)
    {
        for (int i = 0; i < values.Length; i++)
        {
            Total += values[i];
        }
    }
}
