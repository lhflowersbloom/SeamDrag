using static CrossScreenDrag.NativeMethods;

namespace CrossScreenDrag;

internal sealed record SeamGeometry(
    bool IsDualMonitor,
    RECT LeftBounds,
    RECT RightBounds,
    int SeamPixelX,
    double RightOriginY,
    double UnitHeight);

/// <summary>
/// 内置低级鼠标钩子 (WH_MOUSE_LL)：
/// 在独立高优先级 STA 线程上拦截跨中缝或撞击盲区的 WM_MOUSEMOVE，
/// 立即按物理比例定位光标并吞掉未补偿的原生移动事件，消除单光标与拖动跨屏的闪跳与上下偏移。
/// </summary>
internal sealed class SeamCursorHook : IDisposable
{
    private readonly LowLevelMouseProc _hookProc;
    private readonly ManualResetEventSlim _readyEvent = new(false);
    private readonly Thread? _hookThread;

    private SeamGeometry _geometry;
    private volatile bool _enabled;
    private volatile bool _disposed;
    private int _resetTracking = 1;
    private uint _hookThreadId;
    private nint _hookHandle;

    private bool _hasPrev;
    private POINT _prevPt;
    private ScreenSide _prevSide;

    public bool IsInstalled => Volatile.Read(ref _hookHandle) != 0;
    public bool IsActive => _enabled && IsInstalled && Volatile.Read(ref _geometry).IsDualMonitor;

    public SeamCursorHook(SeamGeometry initialGeometry, bool enabled, bool installOsHook = true)
    {
        _geometry = initialGeometry;
        _enabled = enabled;
        _hookProc = HookCallback;

        if (!installOsHook)
        {
            _readyEvent.Set();
            return;
        }

        _hookThread = new Thread(HookThreadLoop)
        {
            IsBackground = true,
            Priority = ThreadPriority.AboveNormal,
            Name = "SeamDrag_MouseHookThread"
        };
        _hookThread.SetApartmentState(ApartmentState.STA);
        _hookThread.Start();
        _readyEvent.Wait();
    }

    public void UpdateConfig(SeamGeometry geometry, bool enabled)
    {
        Volatile.Write(ref _geometry, geometry);
        _enabled = enabled;
        Interlocked.Exchange(ref _resetTracking, 1);
    }

    internal bool TryEvaluateMove(POINT rawPt, SeamGeometry geom, bool cursorClippedToSingleMonitor, out POINT targetPt)
    {
        ScreenSide actualSide = rawPt.X < geom.SeamPixelX ? ScreenSide.Left : ScreenSide.Right;
        if (!geom.IsDualMonitor || cursorClippedToSingleMonitor || Interlocked.Exchange(ref _resetTracking, 0) != 0 || !_hasPrev)
        {
            _prevPt = rawPt;
            _prevSide = actualSide;
            _hasPrev = true;
            targetPt = rawPt;
            return false;
        }

        bool fromLeft = _prevSide == ScreenSide.Left;
        bool wall = fromLeft && rawPt.X == geom.SeamPixelX - 1
                    && (_prevPt.X < rawPt.X || (_prevPt.X == rawPt.X && rawPt.Y == _prevPt.Y))
                    && (rawPt.Y < geom.RightBounds.Top || rawPt.Y >= geom.RightBounds.Bottom);
        if (!wall && actualSide == _prevSide)
        {
            _prevPt = rawPt;
            targetPt = rawPt;
            return false;
        }

        var source = fromLeft ? geom.LeftBounds : geom.RightBounds;
        var target = fromLeft ? geom.RightBounds : geom.LeftBounds;
        bool pushed = !wall
                      && (_prevPt.X < geom.SeamPixelX ? ScreenSide.Left : ScreenSide.Right) == _prevSide
                      && (_prevPt.Y < target.Top || _prevPt.Y >= target.Bottom);
        int srcY = pushed ? _prevPt.Y : rawPt.Y;
        double ratio = (srcY - source.Top) / (double)source.Height
                       + (fromLeft ? -geom.RightOriginY : geom.RightOriginY) / geom.UnitHeight;
        int y = Math.Clamp(target.Top + (int)Math.Round(ratio * target.Height), target.Top, target.Bottom - 1);
        int x = Math.Clamp(wall ? geom.SeamPixelX : rawPt.X, target.Left, target.Right - 1);
        if (!fromLeft && (y < geom.RightBounds.Top || y >= geom.RightBounds.Bottom))
            x = Math.Max(target.Left, Math.Min(x, geom.SeamPixelX - 2));
        targetPt = new POINT { X = x, Y = y };

        if (targetPt.X == rawPt.X && targetPt.Y == rawPt.Y)
        {
            _prevPt = rawPt;
            _prevSide = actualSide;
            return false;
        }

        return true;
    }

    internal void CommitPosition(POINT pt, int seamPixelX)
    {
        _prevPt = pt;
        _prevSide = pt.X < seamPixelX ? ScreenSide.Left : ScreenSide.Right;
        _hasPrev = true;
    }

    private void HookThreadLoop()
    {
        _hookThreadId = GetCurrentThreadId();
        nint handle = SetWindowsHookExW(WH_MOUSE_LL, _hookProc, GetModuleHandleW(null), 0);
        Volatile.Write(ref _hookHandle, handle);
        _readyEvent.Set();

        if (handle == 0)
            return;

        try
        {
            while (GetMessageW(out MSG msg, 0, 0, 0) > 0)
            {
                TranslateMessage(ref msg);
                DispatchMessageW(ref msg);
            }
        }
        finally
        {
            nint current = Interlocked.Exchange(ref _hookHandle, 0);
            if (current != 0)
                UnhookWindowsHookEx(current);
        }
    }

    private nint HookCallback(int nCode, nuint wParam, nint lParam)
    {
        if (nCode >= 0 && wParam == WM_MOUSEMOVE && _enabled)
        {
            var info = System.Runtime.InteropServices.Marshal.PtrToStructure<MSLLHOOKSTRUCT>(lParam);
            var geom = Volatile.Read(ref _geometry);
            bool clippedSingle = geom.IsDualMonitor
                                 && GetClipCursor(out RECT clip)
                                 && (clip.Right <= geom.SeamPixelX || clip.Left >= geom.SeamPixelX);
            if (TryEvaluateMove(info.pt, geom, clippedSingle, out POINT targetPt))
            {
                if (SetCursorPos(targetPt.X, targetPt.Y))
                {
                    CommitPosition(targetPt, geom.SeamPixelX);
                    return 1;
                }

                CommitPosition(info.pt, geom.SeamPixelX);
            }
        }

        return CallNextHookEx(Volatile.Read(ref _hookHandle), nCode, wParam, lParam);
    }

    public void Dispose()
    {
        if (_disposed)
            return;
        _disposed = true;
        _enabled = false;

        if (_hookThread != null && _hookThread.IsAlive && _hookThreadId != 0)
        {
            try
            {
                PostThreadMessageW(_hookThreadId, WM_QUIT, 0, 0);
                _hookThread.Join(500);
            }
            catch
            {
                // ignore
            }
        }

        _readyEvent.Dispose();
    }
}
