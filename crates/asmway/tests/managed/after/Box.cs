namespace Demo;

public static class Box
{
    public static long Total;

    public static void Add(int[] values)
    {
        var seen = new System.Collections.Generic.List<object>();
        for (int i = 0; i < values.Length; i++)
        {
            seen.Add(values[i]);
            Total += values[i];
        }
    }
}
