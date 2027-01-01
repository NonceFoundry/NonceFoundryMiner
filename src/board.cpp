#include "SDK/ADLXHelper/Windows/Cpp/ADLXHelper.h"
#include "SDK/Include/IPerformanceMonitoring3.h"
using namespace adlx;

// Single sampling thread. Refuse ambiguous adapters rather than adding board readings.
extern "C" double nfm_board_watts() {
    static ADLXHelper ad;
    static const auto status = ad.Initialize();
    if (!ADLX_SUCCEEDED(status)) return -1;
    IADLXPerformanceMonitoringServicesPtr perf;
    IADLXGPUListPtr list;
    auto sys = ad.GetSystemServices();
    if (!ADLX_SUCCEEDED(sys->GetPerformanceMonitoringServices(&perf)) ||
        !ADLX_SUCCEEDED(sys->GetGPUs(&list)) || list->Size() != 1) return -1;
    IADLXGPUPtr gpu;
    IADLXGPUMetricsPtr metrics;
    double watts = -1;
    if (!ADLX_SUCCEEDED(list->At(list->Begin(), &gpu)) ||
        !ADLX_SUCCEEDED(perf->GetCurrentGPUMetrics(gpu, &metrics)) ||
        !ADLX_SUCCEEDED(metrics->GPUTotalBoardPower(&watts))) return -1;
    return watts;
}
