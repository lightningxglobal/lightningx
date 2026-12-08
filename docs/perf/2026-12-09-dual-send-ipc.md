# 单合约撮合：同机双路 IPC 实验（Linux 88，2026-12-09）

原版 main 为 ea87ed1313b81cf2e8c591e2eb38e7a342e24c39，与上一轮基线一致。双发版保留每个 symbol 的接收、撮合和回报线程；在本机撮合前，以一个 exclusive IPC publication 向同机备机发送输入序号、业务时间和原始 SBE 命令。对主路径只有一次应用层发布调用；aeron-wrapper 17e338e 可在内部重试 ADMIN_ACTION，背压则返回失败。备机固定为静默角色。实验从空库启动，不包含升主、补发或故障恢复。

环境与负载沿用 [docs/perf/baseline.md](baseline.md) 的 Linux 88 单合约十二档。Ryzen 9 7945HX，BTC_USDT，原始探针 304d1ef9…5725fe，仅修改下单流号 10 → 10000；原生驱动 2dad1ce37c、SHARED 自旋、64 MiB IPC term。驱动、发送、主撮合、接收分别用 CPU 4、6、8、10，备机进程绑定 CPU 2。每格独立进程，400 笔预挂加 10,000 条预热。每格原版和双发版各跑两轮，交替先后顺序；吞吐单位为命令/秒，非新单或成交笔数。定速档受目标速率上限约束。

|场景|上一轮 main 完成/秒|同期 main 完成/秒|双发完成/秒|同期变化|挂单 p50 µs 原→双|挂单 p99 µs 原→双|双发完整轮数|
|---|---:|---:|---:|---:|---:|---:|---:|
|挂撤闭环|813,482|782,186|714,943|-8.60%|2.029 → 2.114|6.247 → 6.627|2/2|
|纯挂单50万|500,000|500,000|500,000|-0.00%|0.857 → 0.921|16,505.766 → 18,101.181|2/2|
|纯挂单80万|800,000|800,000|800,000|-0.00%|1.052 → 2.034|21,233.733 → 23,592.806|2/2|
|成交密集80万|800,000|800,000|800,000|-0.00%|1.122 → 2.500|917.631 → 3,677.547|2/2|
|成交密集100万|1,000,000|1,000,000|1,000,000|-0.00%|0.982 → 3.411|7,556.062 → 19,777.879|2/2|
|混合100万|1,000,000|1,000,000|1,000,000|+0.00%|0.726 → 0.782|8.902 → 1,410.488|2/2|
|混合125万|1,250,000|1,250,000|1,250,000|+0.00%|0.761 → 0.922|6,264.614 → 11,538.703|2/2|
|混合150万|1,500,000|1,500,000|1,500,000|+0.00%|0.791 → 0.982|14,229.178 → 24,571.986|2/2|
|混合160万|1,600,000|1,600,000|1,600,000|+0.00%|0.811 → 1.017|18,508.859 → 53,038.489|2/2|
|混合200万|1,999,990|2,000,000|1,893,657|-5.32%|21,505.895 → 136,941.270|74,096.326 → 206,440.105|2/2|
|混合225万|2,250,000|2,226,807|1,958,703|-12.04%|93,774.353 → 136,628.837|155,144.553 → 205,377.395|2/2|
|混合250万|2,339,294|2,247,115|1,956,949|-12.91%|123,764.431 → 136,879.704|166,852.234 → 206,161.866|2/2|

表中为两轮算术均值，延迟为各轮分位数的均值；完整原始数据包含逐轮挂单、撤单、成交的 p50/p90/p99/p99.9/max、发布重试及在途峰值。双发完整须满足探针校验，并且主备末序号等于预挂＋预热＋正式输入数、发送失败为零、成交号、挂单数和状态摘要相同。摘要覆盖 ESN1 挂单与发号、挂单路由、参与者挂单计数、最近成交价、熔断及逻辑回报序号；不单独证明物理 FIFO 排列。

闭环完成率降低 8.60%。混合 100 万档两轮原版挂单 p99 分别为 8.757 和 9.047 µs，双发版为 1,246.465 和 1,574.512 µs。两版都达到了目标发单速率。混合 250 万档的同期完成率从 224.71 万降至 195.69 万命令/秒（−12.91%）；先前同档 main 单轮为 233.93 万，故用本次交错对照估计改动幅度。真实业务回报包含排队，不能把 p99 的差额解释为单次 IPC offer 的耗时。此次测量包括共用 Media Driver 的额外发布和备机执行，不分解编码、复制、驱动竞争或调度各自的贡献。

启用方式：两个进程使用相同的 SYMBOLS、数据库和 Aeron IPC 目录，先启动 MATCHER_EXPERIMENT_ROLE=standby，再启动 MATCHER_EXPERIMENT_ROLE=primary。备机订阅流号为订单流号的负值。单实例内角色固定；启动测试使用相同初始状态和独立 CPU。MATCHER_EXPERIMENT_PROOF_AT 指定要核对的输入总数（含预挂和预热），空批次时输出 replica-proof。普通进程不设以上变量。

负对照：仅启动主机，50,400 条输入的副本发送全部报告失败，40,000 条正式挂撤仍完整回报，原始探针 errors=0。

## 混合 100 万档逐线程绑核复核

88 的逻辑 CPU 2、4、6、8、10 各属不同物理核，CPU 0–11 为隔离核。沿用相同探针、二进制、负载和核心位置，交错执行以下两种布局各四轮，每轮每个版本各 450 万条正式命令。运行中通过 /proc/PID/task 读取各线程允许的 CPU。

原布局通过 taskset 将整个撮合进程绑核，主进程管理线程与 symbol 线程共享 CPU 8，备机两线程共享 CPU 2。分离布局将主备管理线程限制到 CPU 12–31，通过 ENGINE_MATCH_CORES 将两个 symbol 线程单独固定在 CPU 8 和 2。两种布局中探针发单和收回报线程分别固定在 6 和 10，驱动主线程和 async-executor 均在 4。记录的是线程亲和掩码，无法据此排除中断或后台负载。

|布局|版本|轮次|挂单 p50 (µs)|挂单 p99 (µs)|峰值在途命令数|
|---|---|---:|---:|---:|---:|
|原布局|base|1|0.711|7.644|809|
|原布局|base|2|0.722|8.436|990|
|原布局|base|3|0.731|8.656|1252|
|原布局|base|4|0.741|9.377|1412|
|原布局|dual|1|0.762|499.819|2411|
|原布局|dual|2|0.802|1223.791|3019|
|原布局|dual|3|0.781|1375.948|3313|
|原布局|dual|4|0.781|1494.520|3041|
|管理线程分离|base|1|0.721|8.135|1207|
|管理线程分离|base|2|0.732|7.735|668|
|管理线程分离|base|3|0.722|8.196|1052|
|管理线程分离|base|4|0.722|8.396|1175|
|管理线程分离|dual|1|0.772|271.390|2300|
|管理线程分离|dual|2|0.781|615.547|2514|
|管理线程分离|dual|3|0.781|1117.431|2874|
|管理线程分离|dual|4|0.781|1271.832|3115|

16 轮均完整收齐 450 万条正式命令，8 轮双发的主备摘要均匹配，复制发送失败数为零。探针计时从发布前到接收线程解码并记录 OrderUpdate，包含进出流和排队。上述复测只改变管理线程位置，没有独立测量一次复制的耗时，也没有定位发生停顿的线程。

## 原始结果

```text
cancel_closed.base.r1 sender_cpu=6 receiver_cpu=10
cancel_closed.base.r1 exit 0
ipc profile=cancel target=0 closed=true n=40000 completed=40000 trades=0 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=799474.65 completed_per_s=799469.04 drain_us=0.351 peak_inflight=1
accepted: n=20000 p50=1.994 p90=3.156 p99=6.091 p99.9=8.155 max=13.295 us
cancelled: n=20000 p50=0.461 p90=0.551 p99=2.855 p99.9=3.486 max=5.770 us
cancel_closed.dual.r1 sender_cpu=6 receiver_cpu=10
cancel_closed.dual.r1 exit 0
ipc profile=cancel target=0 closed=true n=40000 completed=40000 trades=0 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=730548.72 completed_per_s=730544.70 drain_us=0.301 peak_inflight=1
accepted: n=20000 p50=2.074 p90=3.376 p99=6.352 p99.9=8.947 max=13.956 us
cancelled: n=20000 p50=0.481 p90=0.581 p99=3.036 p99.9=6.312 max=8.425 us
PAIR cancel_closed.dual.r1 valid=True primary= ('50400', '0', '0', '400', '5d0ac02dbacc7f29') standby= ('50400', '0', '0', '400', '5d0ac02dbacc7f29')
rest_500k.dual.r1 sender_cpu=6 receiver_cpu=10
rest_500k.dual.r1 exit 0
ipc profile=rest target=500000 closed=false n=1000000 completed=1000000 trades=0 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=500000.45 completed_per_s=499999.65 drain_us=3.206 peak_inflight=14208
accepted: n=1000000 p50=0.911 p90=6.813 p99=17446.946 p99.9=27447.616 max=28415.766 us
PAIR rest_500k.dual.r1 valid=True primary= ('1010400', '0', '0', '1010400', '826ae2eb2f835fc5') standby= ('1010400', '0', '0', '1010400', '826ae2eb2f835fc5')
rest_500k.base.r1 sender_cpu=6 receiver_cpu=10
rest_500k.base.r1 exit 0
ipc profile=rest target=500000 closed=false n=1000000 completed=1000000 trades=0 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=500000.45 completed_per_s=499999.69 drain_us=3.035 peak_inflight=13925
accepted: n=1000000 p50=0.851 p90=4.479 p99=15896.641 p99.9=26722.953 max=27846.045 us
rest_800k.base.r1 sender_cpu=6 receiver_cpu=10
rest_800k.base.r1 exit 0
ipc profile=rest target=800000 closed=false n=1600000 completed=1600000 trades=0 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=800000.42 completed_per_s=800000.12 drain_us=0.741 peak_inflight=22165
accepted: n=1600000 p50=1.022 p90=8.756 p99=20259.416 p99.9=27099.261 max=27705.781 us
rest_800k.dual.r1 sender_cpu=6 receiver_cpu=10
rest_800k.dual.r1 exit 0
ipc profile=rest target=800000 closed=false n=1600000 completed=1600000 trades=0 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=800000.42 completed_per_s=800000.03 drain_us=0.972 peak_inflight=22873
accepted: n=1600000 p50=1.834 p90=1158.469 p99=23146.757 p99.9=28207.365 max=28591.027 us
PAIR rest_800k.dual.r1 valid=True primary= ('1610400', '0', '0', '1610400', '9950b44b8facdfa5') standby= ('1610400', '0', '0', '1610400', '9950b44b8facdfa5')
trade_1m.dual.r1 sender_cpu=6 receiver_cpu=10
trade_1m.dual.r1 exit 0
ipc profile=trade target=1000000 closed=false n=2500000 completed=2500000 trades=1250000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1000000.33 completed_per_s=1000000.02 drain_us=0.771 peak_inflight=18195
accepted: n=1250000 p50=3.005 p90=9260.357 p99=17858.229 p99.9=18158.475 max=18194.462 us
filled: n=1250000 p50=3.257 p90=9259.786 p99=17858.220 p99.9=18158.584 max=18194.542 us
PAIR trade_1m.dual.r1 valid=True primary= ('2510400', '0', '1255000', '400', '0de0c03538bad919') standby= ('2510400', '0', '1255000', '400', '0de0c03538bad919')
trade_1m.base.r1 sender_cpu=6 receiver_cpu=10
trade_1m.base.r1 exit 0
ipc profile=trade target=1000000 closed=false n=2500000 completed=2500000 trades=1250000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1000000.33 completed_per_s=1000000.05 drain_us=0.701 peak_inflight=7796
accepted: n=1250000 p50=0.942 p90=6.252 p99=7244.987 p99.9=7766.749 max=7794.731 us
filled: n=1250000 p50=1.102 p90=6.321 p99=7244.787 p99.9=7766.728 max=7795.302 us
mixed_1m.base.r1 sender_cpu=6 receiver_cpu=10
mixed_1m.base.r1 exit 0
ipc profile=mixed target=1000000 closed=false n=4500000 completed=4500000 trades=225000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1000000.18 completed_per_s=1000000.09 drain_us=0.390 peak_inflight=1249
accepted: n=2250000 p50=0.731 p90=2.594 p99=8.757 p99.9=1187.644 max=1248.148 us
cancelled: n=2025000 p50=0.511 p90=2.324 p99=8.566 p99.9=1186.993 max=1247.436 us
filled: n=225000 p50=0.842 p90=3.226 p99=9.027 p99.9=1186.863 max=1245.543 us
mixed_1m.dual.r1 sender_cpu=6 receiver_cpu=10
mixed_1m.dual.r1 exit 0
ipc profile=mixed target=1000000 closed=false n=4500000 completed=4500000 trades=225000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1000000.18 completed_per_s=1000000.09 drain_us=0.380 peak_inflight=3047
accepted: n=2250000 p50=0.782 p90=3.938 p99=1246.465 p99.9=2969.715 max=3046.219 us
cancelled: n=2025000 p50=0.531 p90=3.617 p99=1245.903 p99.9=2969.174 max=3046.430 us
filled: n=225000 p50=0.882 p90=4.318 p99=1246.034 p99.9=2969.786 max=3045.338 us
PAIR mixed_1m.dual.r1 valid=True primary= ('4510400', '0', '225500', '400', '21144180d7a9b036') standby= ('4510400', '0', '225500', '400', '21144180d7a9b036')
mixed_2m.dual.r1 sender_cpu=6 receiver_cpu=10
mixed_2m.dual.r1 exit 0
ipc profile=mixed target=2000000 closed=false n=4000000 completed=4000000 trades=200000 all_trade_details_ok=true errors=0 publish_retries=471 sent_per_s=2000000.26 completed_per_s=1890252.35 drain_us=116119.838 peak_inflight=327102
accepted: n=2000000 p50=137365.187 p90=192159.179 p99=206863.176 p99.9=209341.486 max=210113.419 us
cancelled: n=1800000 p50=137364.837 p90=192158.658 p99=206862.793 p99.9=209341.065 max=210112.938 us
filled: n=200000 p50=137365.659 p90=192159.258 p99=206862.403 p99.9=209340.544 max=210106.656 us
PAIR mixed_2m.dual.r1 valid=True primary= ('4010400', '0', '200500', '400', '29688920af89bcef') standby= ('4010400', '0', '200500', '400', '29688920af89bcef')
mixed_2m.base.r1 sender_cpu=6 receiver_cpu=10
mixed_2m.base.r1 exit 0
ipc profile=mixed target=2000000 closed=false n=4000000 completed=4000000 trades=200000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=2000000.32 completed_per_s=1999999.70 drain_us=0.622 peak_inflight=134535
accepted: n=2000000 p50=13702.704 p90=59623.835 p99=66464.191 p99.9=67168.495 max=67267.031 us
cancelled: n=1800000 p50=13702.433 p90=59623.615 p99=66464.020 p99.9=67168.495 max=67266.580 us
filled: n=200000 p50=13701.711 p90=59624.756 p99=66464.421 p99.9=67168.966 max=67266.219 us
mixed_225m.base.r1 sender_cpu=6 receiver_cpu=10
mixed_225m.base.r1 exit 0
ipc profile=mixed target=2250000 closed=false n=4500000 completed=4500000 trades=225000 all_trade_details_ok=true errors=0 publish_retries=94 sent_per_s=2250000.29 completed_per_s=2222618.39 drain_us=24639.323 peak_inflight=323960
accepted: n=2250000 p50=94102.154 p90=135572.505 p99=154201.104 p99.9=155191.065 max=155297.767 us
cancelled: n=2025000 p50=94102.014 p90=135572.465 p99=154201.004 p99.9=155190.745 max=155297.536 us
filled: n=225000 p50=94102.174 p90=135570.752 p99=154201.855 p99.9=155191.076 max=155297.466 us
mixed_225m.dual.r1 sender_cpu=6 receiver_cpu=10
mixed_225m.dual.r1 exit 0
ipc profile=mixed target=2250000 closed=false n=4500000 completed=4500000 trades=225000 all_trade_details_ok=true errors=0 publish_retries=674 sent_per_s=2071431.20 completed_per_s=1964339.48 drain_us=118435.353 peak_inflight=327721
accepted: n=2250000 p50=136020.818 p90=194031.660 p99=205290.888 p99.9=206718.744 max=207389.254 us
cancelled: n=2025000 p50=136020.569 p90=194031.389 p99=205290.797 p99.9=206718.883 max=207388.192 us
filled: n=225000 p50=136021.080 p90=194031.680 p99=205290.277 p99.9=206718.042 max=207388.974 us
PAIR mixed_225m.dual.r1 valid=True primary= ('4510400', '0', '225500', '400', '762f3c29755da092') standby= ('4510400', '0', '225500', '400', '762f3c29755da092')
mixed_250m.dual.r1 sender_cpu=6 receiver_cpu=10
mixed_250m.dual.r1 exit 0
ipc profile=mixed target=2500000 closed=false n=4500000 completed=4500000 trades=225000 all_trade_details_ok=true errors=0 publish_retries=713 sent_per_s=2069167.55 completed_per_s=1959553.38 drain_us=121654.016 peak_inflight=327499
accepted: n=2250000 p50=136572.637 p90=196352.977 p99=205745.412 p99.9=207621.832 max=208293.004 us
cancelled: n=2025000 p50=136572.356 p90=196352.416 p99=205745.012 p99.9=207621.501 max=208293.144 us
filled: n=225000 p50=136572.647 p90=196354.048 p99=205746.414 p99.9=207620.859 max=208282.624 us
PAIR mixed_250m.dual.r1 valid=True primary= ('4510400', '0', '225500', '400', 'e909e533f2aec0c0') standby= ('4510400', '0', '225500', '400', 'e909e533f2aec0c0')
mixed_250m.base.r1 sender_cpu=6 receiver_cpu=10
mixed_250m.base.r1 exit 0
ipc profile=mixed target=2500000 closed=false n=4500000 completed=4500000 trades=225000 all_trade_details_ok=true errors=0 publish_retries=516 sent_per_s=2379267.50 completed_per_s=2248717.88 drain_us=109801.905 peak_inflight=326825
accepted: n=2250000 p50=123621.657 p90=155808.236 p99=166714.189 p99.9=168145.401 max=168816.564 us
cancelled: n=2025000 p50=123621.497 p90=155808.005 p99=166714.018 p99.9=168145.360 max=168815.451 us
filled: n=225000 p50=123621.808 p90=155807.945 p99=166713.167 p99.9=168144.489 max=168816.213 us
trade_800k.base.r1 sender_cpu=6 receiver_cpu=10
trade_800k.base.r1 exit 0
ipc profile=trade target=800000 closed=false n=1600000 completed=1600000 trades=800000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=800000.43 completed_per_s=800000.22 drain_us=0.521 peak_inflight=735
accepted: n=800000 p50=1.072 p90=5.611 p99=507.745 p99.9=874.896 max=917.035 us
filled: n=800000 p50=1.193 p90=5.561 p99=507.966 p99.9=874.795 max=917.986 us
trade_800k.dual.r1 sender_cpu=6 receiver_cpu=10
trade_800k.dual.r1 exit 0
ipc profile=trade target=800000 closed=false n=1600000 completed=1600000 trades=800000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=800000.43 completed_per_s=800000.18 drain_us=0.621 peak_inflight=2563
accepted: n=800000 p50=2.355 p90=8.676 p99=3005.203 p99.9=3177.026 max=3202.483 us
filled: n=800000 p50=2.595 p90=8.265 p99=3004.962 p99.9=3176.936 max=3203.295 us
PAIR trade_800k.dual.r1 valid=True primary= ('1610400', '0', '805000', '400', 'b2e70d9257eae000') standby= ('1610400', '0', '805000', '400', 'b2e70d9257eae000')
mixed_125m.dual.r1 sender_cpu=6 receiver_cpu=10
mixed_125m.dual.r1 exit 0
ipc profile=mixed target=1250000 closed=false n=3750000 completed=3750000 trades=187500 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1250000.26 completed_per_s=1250000.10 drain_us=0.381 peak_inflight=15501
accepted: n=1875000 p50=0.932 p90=7.695 p99=11754.910 p99.9=12371.479 max=12399.972 us
cancelled: n=1687500 p50=0.581 p90=7.585 p99=11754.379 p99.9=12371.149 max=12400.163 us
filled: n=187500 p50=1.092 p90=7.955 p99=11753.527 p99.9=12371.620 max=12399.021 us
PAIR mixed_125m.dual.r1 valid=True primary= ('3760400', '0', '188000', '400', 'cafd8e9e6e455679') standby= ('3760400', '0', '188000', '400', 'cafd8e9e6e455679')
mixed_125m.base.r1 sender_cpu=6 receiver_cpu=10
mixed_125m.base.r1 exit 0
ipc profile=mixed target=1250000 closed=false n=3750000 completed=3750000 trades=187500 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1250000.26 completed_per_s=1250000.11 drain_us=0.350 peak_inflight=9478
accepted: n=1875000 p50=0.761 p90=4.699 p99=6581.399 p99.9=7548.949 max=7580.989 us
cancelled: n=1687500 p50=0.531 p90=4.529 p99=6581.098 p99.9=7548.598 max=7581.741 us
filled: n=187500 p50=0.862 p90=4.959 p99=6580.196 p99.9=7548.749 max=7576.832 us
mixed_15m.base.r1 sender_cpu=6 receiver_cpu=10
mixed_15m.base.r1 exit 0
ipc profile=mixed target=1500000 closed=false n=4500000 completed=4500000 trades=225000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1500000.25 completed_per_s=1500000.07 drain_us=0.361 peak_inflight=22072
accepted: n=2250000 p50=0.791 p90=6.542 p99=14057.571 p99.9=14683.818 max=14714.346 us
cancelled: n=2025000 p50=0.551 p90=6.392 p99=14057.320 p99.9=14683.608 max=14714.506 us
filled: n=225000 p50=0.902 p90=6.743 p99=14057.471 p99.9=14683.628 max=14711.691 us
mixed_15m.dual.r1 sender_cpu=6 receiver_cpu=10
mixed_15m.dual.r1 exit 0
ipc profile=mixed target=1500000 closed=false n=4500000 completed=4500000 trades=225000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1500000.25 completed_per_s=1500000.05 drain_us=0.391 peak_inflight=37674
accepted: n=2250000 p50=0.982 p90=16786.242 p99=24902.868 p99.9=25066.146 max=25115.890 us
cancelled: n=2025000 p50=0.681 p90=16786.193 p99=24902.668 p99.9=25066.016 max=25115.559 us
filled: n=225000 p50=1.322 p90=16786.324 p99=24903.401 p99.9=25066.417 max=25114.998 us
PAIR mixed_15m.dual.r1 valid=True primary= ('4510400', '0', '225500', '400', '9bb3a9a33a848f7f') standby= ('4510400', '0', '225500', '400', '9bb3a9a33a848f7f')
mixed_16m.dual.r1 sender_cpu=6 receiver_cpu=10
mixed_16m.dual.r1 exit 0
ipc profile=mixed target=1600000 closed=false n=4800000 completed=4800000 trades=240000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1600000.23 completed_per_s=1600000.04 drain_us=0.360 peak_inflight=83636
accepted: n=2400000 p50=1.012 p90=46303.432 p99=51835.196 p99.9=52230.299 max=52272.187 us
cancelled: n=2160000 p50=0.751 p90=46303.331 p99=51834.946 p99.9=52230.118 max=52272.438 us
filled: n=240000 p50=1.452 p90=46304.013 p99=51834.905 p99.9=52230.529 max=52267.599 us
PAIR mixed_16m.dual.r1 valid=True primary= ('4810400', '0', '240500', '400', 'd04fc5bd5b5ed6ec') standby= ('4810400', '0', '240500', '400', 'd04fc5bd5b5ed6ec')
mixed_16m.base.r1 sender_cpu=6 receiver_cpu=10
mixed_16m.base.r1 exit 0
ipc profile=mixed target=1600000 closed=false n=4800000 completed=4800000 trades=240000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1600000.25 completed_per_s=1600000.03 drain_us=0.400 peak_inflight=27941
accepted: n=2400000 p50=0.801 p90=8.216 p99=16929.603 p99.9=17438.319 max=17462.343 us
cancelled: n=2160000 p50=0.561 p90=8.095 p99=16929.222 p99.9=17438.048 max=17462.924 us
filled: n=240000 p50=0.912 p90=8.446 p99=16929.463 p99.9=17438.489 max=17457.795 us
cancel_closed.dual.r2 sender_cpu=6 receiver_cpu=10
cancel_closed.dual.r2 exit 0
ipc profile=cancel target=0 closed=true n=40000 completed=40000 trades=0 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=699346.56 completed_per_s=699341.79 drain_us=0.390 peak_inflight=1
accepted: n=20000 p50=2.154 p90=3.517 p99=6.903 p99.9=9.388 max=15.118 us
cancelled: n=20000 p50=0.501 p90=0.611 p99=3.156 p99.9=6.522 max=8.116 us
PAIR cancel_closed.dual.r2 valid=True primary= ('50400', '0', '0', '400', 'c4ed32d68db420bd') standby= ('50400', '0', '0', '400', 'c4ed32d68db420bd')
cancel_closed.base.r2 sender_cpu=6 receiver_cpu=10
cancel_closed.base.r2 exit 0
ipc profile=cancel target=0 closed=true n=40000 completed=40000 trades=0 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=764907.75 completed_per_s=764902.47 drain_us=0.361 peak_inflight=1
accepted: n=20000 p50=2.064 p90=3.276 p99=6.402 p99.9=8.916 max=15.730 us
cancelled: n=20000 p50=0.481 p90=0.571 p99=2.975 p99.9=3.446 max=6.302 us
rest_500k.base.r2 sender_cpu=6 receiver_cpu=10
rest_500k.base.r2 exit 0
ipc profile=rest target=500000 closed=false n=1000000 completed=1000000 trades=0 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=500000.46 completed_per_s=499999.61 drain_us=3.386 peak_inflight=14468
accepted: n=1000000 p50=0.862 p90=4.919 p99=17114.890 p99.9=27819.054 max=28931.957 us
rest_500k.dual.r2 sender_cpu=6 receiver_cpu=10
rest_500k.dual.r2 exit 0
ipc profile=rest target=500000 closed=false n=1000000 completed=1000000 trades=0 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=500000.45 completed_per_s=499999.64 drain_us=3.246 peak_inflight=14626
accepted: n=1000000 p50=0.932 p90=7.704 p99=18755.417 p99.9=28274.170 max=29250.397 us
PAIR rest_500k.dual.r2 valid=True primary= ('1010400', '0', '0', '1010400', '3d89a95300cac860') standby= ('1010400', '0', '0', '1010400', '3d89a95300cac860')
rest_800k.dual.r2 sender_cpu=6 receiver_cpu=10
rest_800k.dual.r2 exit 0
ipc profile=rest target=800000 closed=false n=1600000 completed=1600000 trades=0 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=800000.43 completed_per_s=800000.16 drain_us=0.681 peak_inflight=23603
accepted: n=1600000 p50=2.235 p90=2006.995 p99=24038.855 p99.9=29048.987 max=29503.392 us
PAIR rest_800k.dual.r2 valid=True primary= ('1610400', '0', '0', '1610400', 'e6334c51ede7a6cc') standby= ('1610400', '0', '0', '1610400', 'e6334c51ede7a6cc')
rest_800k.base.r2 sender_cpu=6 receiver_cpu=10
rest_800k.base.r2 exit 0
ipc profile=rest target=800000 closed=false n=1600000 completed=1600000 trades=0 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=800000.45 completed_per_s=800000.18 drain_us=0.671 peak_inflight=23281
accepted: n=1600000 p50=1.082 p90=11.412 p99=22208.050 p99.9=28582.981 max=29100.344 us
trade_1m.base.r2 sender_cpu=6 receiver_cpu=10
trade_1m.base.r2 exit 0
ipc profile=trade target=1000000 closed=false n=2500000 completed=2500000 trades=1250000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1000000.33 completed_per_s=1000000.04 drain_us=0.711 peak_inflight=8280
accepted: n=1250000 p50=1.022 p90=6.602 p99=7867.137 p99.9=8256.239 max=8279.432 us
filled: n=1250000 p50=1.202 p90=6.683 p99=7867.017 p99.9=8256.069 max=8279.192 us
trade_1m.dual.r2 sender_cpu=6 receiver_cpu=10
trade_1m.dual.r2 exit 0
ipc profile=trade target=1000000 closed=false n=2500000 completed=2500000 trades=1250000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1000000.32 completed_per_s=1000000.04 drain_us=0.702 peak_inflight=21965
accepted: n=1250000 p50=3.817 p90=16466.191 p99=21697.530 p99.9=21914.929 max=21964.392 us
filled: n=1250000 p50=3.937 p90=16466.100 p99=21697.511 p99.9=21914.819 max=21964.623 us
PAIR trade_1m.dual.r2 valid=True primary= ('2510400', '0', '1255000', '400', '58b02a24ce295bc5') standby= ('2510400', '0', '1255000', '400', '58b02a24ce295bc5')
mixed_1m.dual.r2 sender_cpu=6 receiver_cpu=10
mixed_1m.dual.r2 exit 0
ipc profile=mixed target=1000000 closed=false n=4500000 completed=4500000 trades=225000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1000000.18 completed_per_s=1000000.09 drain_us=0.401 peak_inflight=3400
accepted: n=2250000 p50=0.781 p90=4.018 p99=1574.512 p99.9=3362.063 max=3398.793 us
cancelled: n=2025000 p50=0.531 p90=3.697 p99=1573.930 p99.9=3361.702 max=3399.745 us
filled: n=225000 p50=0.881 p90=4.378 p99=1573.159 p99.9=3361.562 max=3398.081 us
PAIR mixed_1m.dual.r2 valid=True primary= ('4510400', '0', '225500', '400', 'd4b674d7f3532c91') standby= ('4510400', '0', '225500', '400', 'd4b674d7f3532c91')
mixed_1m.base.r2 sender_cpu=6 receiver_cpu=10
mixed_1m.base.r2 exit 0
ipc profile=mixed target=1000000 closed=false n=4500000 completed=4500000 trades=225000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1000000.15 completed_per_s=1000000.08 drain_us=0.311 peak_inflight=1441
accepted: n=2250000 p50=0.722 p90=2.605 p99=9.047 p99.9=1360.408 max=1439.728 us
cancelled: n=2025000 p50=0.511 p90=2.344 p99=8.887 p99.9=1359.848 max=1439.598 us
filled: n=225000 p50=0.831 p90=3.227 p99=9.228 p99.9=1360.398 max=1436.652 us
mixed_2m.base.r2 sender_cpu=6 receiver_cpu=10
mixed_2m.base.r2 exit 0
ipc profile=mixed target=2000000 closed=false n=4000000 completed=4000000 trades=200000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=2000000.31 completed_per_s=1999999.88 drain_us=0.431 peak_inflight=165336
accepted: n=2000000 p50=29309.087 p90=73238.242 p99=81728.462 p99.9=82567.340 max=82667.228 us
cancelled: n=1800000 p50=29308.706 p90=73238.112 p99=81728.281 p99.9=82567.230 max=82667.619 us
filled: n=200000 p50=29309.497 p90=73237.661 p99=81728.472 p99.9=82567.430 max=82667.569 us
mixed_2m.dual.r2 sender_cpu=6 receiver_cpu=10
mixed_2m.dual.r2 exit 0
ipc profile=mixed target=2000000 closed=false n=4000000 completed=4000000 trades=200000 all_trade_details_ok=true errors=0 publish_retries=455 sent_per_s=2000000.32 completed_per_s=1897061.50 drain_us=108524.482 peak_inflight=327339
accepted: n=2000000 p50=136517.353 p90=191332.363 p99=206017.033 p99.9=208466.851 max=209118.969 us
cancelled: n=1800000 p50=136517.031 p90=191332.153 p99=206016.974 p99.9=208466.872 max=209119.139 us
filled: n=200000 p50=136517.923 p90=191332.283 p99=206017.955 p99.9=208467.612 max=209119.019 us
PAIR mixed_2m.dual.r2 valid=True primary= ('4010400', '0', '200500', '400', '20ea551552a7ef1c') standby= ('4010400', '0', '200500', '400', '20ea551552a7ef1c')
mixed_225m.dual.r2 sender_cpu=6 receiver_cpu=10
mixed_225m.dual.r2 exit 0
ipc profile=mixed target=2250000 closed=false n=4500000 completed=4500000 trades=225000 all_trade_details_ok=true errors=0 publish_retries=671 sent_per_s=2060321.87 completed_per_s=1953065.69 drain_us=119945.212 peak_inflight=327811
accepted: n=2250000 p50=137236.856 p90=194374.024 p99=205463.902 p99.9=206968.804 max=207476.187 us
cancelled: n=2025000 p50=137236.596 p90=194373.743 p99=205463.442 p99.9=206968.322 max=207476.348 us
filled: n=225000 p50=137237.367 p90=194374.004 p99=205464.003 p99.9=206967.952 max=207467.842 us
PAIR mixed_225m.dual.r2 valid=True primary= ('4510400', '0', '225500', '400', '4a80f082f986d8ad') standby= ('4510400', '0', '225500', '400', '4a80f082f986d8ad')
mixed_225m.base.r2 sender_cpu=6 receiver_cpu=10
mixed_225m.base.r2 exit 0
ipc profile=mixed target=2250000 closed=false n=4500000 completed=4500000 trades=225000 all_trade_details_ok=true errors=0 publish_retries=110 sent_per_s=2250000.27 completed_per_s=2230995.11 drain_us=17037.385 peak_inflight=323635
accepted: n=2250000 p50=93446.552 p90=137625.607 p99=156088.002 p99.9=157385.643 max=157593.535 us
cancelled: n=2025000 p50=93446.372 p90=137625.647 p99=156087.662 p99.9=157385.413 max=157593.284 us
filled: n=225000 p50=93446.461 p90=137624.615 p99=156088.483 p99.9=157384.150 max=157593.465 us
mixed_250m.base.r2 sender_cpu=6 receiver_cpu=10
mixed_250m.base.r2 exit 0
ipc profile=mixed target=2500000 closed=false n=4500000 completed=4500000 trades=225000 all_trade_details_ok=true errors=0 publish_retries=522 sent_per_s=2375880.10 completed_per_s=2245512.58 drain_us=109961.814 peak_inflight=327023
accepted: n=2250000 p50=123907.204 p90=155978.356 p99=166990.279 p99.9=168422.312 max=168846.870 us
cancelled: n=2025000 p50=123906.973 p90=155978.327 p99=166989.937 p99.9=168422.382 max=168846.690 us
filled: n=225000 p50=123907.265 p90=155978.206 p99=166990.730 p99.9=168421.541 max=168846.629 us
mixed_250m.dual.r2 sender_cpu=6 receiver_cpu=10
mixed_250m.dual.r2 exit 0
ipc profile=mixed target=2500000 closed=false n=4500000 completed=4500000 trades=225000 all_trade_details_ok=true errors=0 publish_retries=710 sent_per_s=2064488.70 completed_per_s=1954344.93 drain_us=122845.347 peak_inflight=327988
accepted: n=2250000 p50=137186.772 p90=197297.052 p99=206578.319 p99.9=208932.438 max=209928.720 us
cancelled: n=2025000 p50=137186.482 p90=197296.651 p99=206578.048 p99.9=208932.487 max=209928.860 us
filled: n=225000 p50=137186.983 p90=197297.213 p99=206577.467 p99.9=208932.616 max=209928.459 us
PAIR mixed_250m.dual.r2 valid=True primary= ('4510400', '0', '225500', '400', '30d8052d8c1244ef') standby= ('4510400', '0', '225500', '400', '30d8052d8c1244ef')
trade_800k.dual.r2 sender_cpu=6 receiver_cpu=10
trade_800k.dual.r2 exit 0
ipc profile=trade target=800000 closed=false n=1600000 completed=1600000 trades=800000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=800000.42 completed_per_s=800000.12 drain_us=0.751 peak_inflight=3652
accepted: n=800000 p50=2.645 p90=9.718 p99=4349.891 p99.9=4536.552 max=4564.115 us
filled: n=800000 p50=2.826 p90=9.297 p99=4349.491 p99.9=4536.192 max=4564.074 us
PAIR trade_800k.dual.r2 valid=True primary= ('1610400', '0', '805000', '400', '96940250809aeb91') standby= ('1610400', '0', '805000', '400', '96940250809aeb91')
trade_800k.base.r2 sender_cpu=6 receiver_cpu=10
trade_800k.base.r2 exit 0
ipc profile=trade target=800000 closed=false n=1600000 completed=1600000 trades=800000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=800000.42 completed_per_s=800000.15 drain_us=0.671 peak_inflight=1362
accepted: n=800000 p50=1.172 p90=5.761 p99=1327.517 p99.9=1671.684 max=1701.971 us
filled: n=800000 p50=1.242 p90=5.731 p99=1327.427 p99.9=1671.423 max=1701.330 us
mixed_125m.base.r2 sender_cpu=6 receiver_cpu=10
mixed_125m.base.r2 exit 0
ipc profile=mixed target=1250000 closed=false n=3750000 completed=3750000 trades=187500 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1250000.26 completed_per_s=1250000.03 drain_us=0.541 peak_inflight=8569
accepted: n=1875000 p50=0.761 p90=4.678 p99=5947.828 p99.9=6820.729 max=6854.082 us
cancelled: n=1687500 p50=0.531 p90=4.508 p99=5947.747 p99.9=6820.368 max=6853.331 us
filled: n=187500 p50=0.862 p90=4.879 p99=5946.545 p99.9=6820.819 max=6854.844 us
mixed_125m.dual.r2 sender_cpu=6 receiver_cpu=10
mixed_125m.dual.r2 exit 0
ipc profile=mixed target=1250000 closed=false n=3750000 completed=3750000 trades=187500 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1250000.26 completed_per_s=1250000.11 drain_us=0.360 peak_inflight=14939
accepted: n=1875000 p50=0.912 p90=7.484 p99=11322.497 p99.9=11908.418 max=11950.697 us
cancelled: n=1687500 p50=0.581 p90=7.364 p99=11321.935 p99.9=11907.937 max=11949.926 us
filled: n=187500 p50=1.102 p90=7.755 p99=11322.485 p99.9=11908.198 max=11945.667 us
PAIR mixed_125m.dual.r2 valid=True primary= ('3760400', '0', '188000', '400', 'd03722538649b1ab') standby= ('3760400', '0', '188000', '400', 'd03722538649b1ab')
mixed_15m.dual.r2 sender_cpu=6 receiver_cpu=10
mixed_15m.dual.r2 exit 0
ipc profile=mixed target=1500000 closed=false n=4500000 completed=4500000 trades=225000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1500000.12 completed_per_s=1500000.09 drain_us=0.070 peak_inflight=36610
accepted: n=2250000 p50=0.982 p90=15149.134 p99=24241.105 p99.9=24380.798 max=24405.885 us
cancelled: n=2025000 p50=0.681 p90=15148.713 p99=24241.085 p99.9=24380.707 max=24406.506 us
filled: n=225000 p50=1.302 p90=15149.264 p99=24241.195 p99.9=24380.757 max=24403.861 us
PAIR mixed_15m.dual.r2 valid=True primary= ('4510400', '0', '225500', '400', 'f0f7cf4dbad9fd14') standby= ('4510400', '0', '225500', '400', 'f0f7cf4dbad9fd14')
mixed_15m.base.r2 sender_cpu=6 receiver_cpu=10
mixed_15m.base.r2 exit 0
ipc profile=mixed target=1500000 closed=false n=4500000 completed=4500000 trades=225000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1500000.18 completed_per_s=1500000.06 drain_us=0.250 peak_inflight=22666
accepted: n=2250000 p50=0.791 p90=6.552 p99=14400.786 p99.9=15086.055 max=15110.632 us
cancelled: n=2025000 p50=0.551 p90=6.412 p99=14400.565 p99.9=15085.885 max=15110.231 us
filled: n=225000 p50=0.902 p90=6.773 p99=14401.378 p99.9=15085.684 max=15108.638 us
mixed_16m.base.r2 sender_cpu=6 receiver_cpu=10
mixed_16m.base.r2 exit 0
ipc profile=mixed target=1600000 closed=false n=4800000 completed=4800000 trades=240000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1600000.24 completed_per_s=1600000.04 drain_us=0.361 peak_inflight=33165
accepted: n=2400000 p50=0.822 p90=9.448 p99=20088.114 p99.9=20700.586 max=20727.276 us
cancelled: n=2160000 p50=0.571 p90=9.328 p99=20087.914 p99.9=20700.315 max=20727.646 us
filled: n=240000 p50=0.961 p90=9.648 p99=20087.873 p99.9=20700.355 max=20725.152 us
mixed_16m.dual.r2 sender_cpu=6 receiver_cpu=10
mixed_16m.dual.r2 exit 0
ipc profile=mixed target=1600000 closed=false n=4800000 completed=4800000 trades=240000 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=1600000.24 completed_per_s=1600000.03 drain_us=0.391 peak_inflight=87646
accepted: n=2400000 p50=1.022 p90=49552.532 p99=54241.782 p99.9=54736.502 max=54778.481 us
cancelled: n=2160000 p50=0.752 p90=49552.382 p99=54241.491 p99.9=54736.422 max=54778.681 us
filled: n=240000 p50=1.453 p90=49552.833 p99=54242.002 p99.9=54736.603 max=54776.918 us
PAIR mixed_16m.dual.r2 valid=True primary= ('4810400', '0', '240500', '400', '998699f14bb74e5a') standby= ('4810400', '0', '240500', '400', '998699f14bb74e5a')
```

## 无备机负对照

```text
missing_standby.dual.r1 sender_cpu=6 receiver_cpu=10
missing_standby.dual.r1 exit 0
ipc profile=cancel target=0 closed=true n=40000 completed=40000 trades=0 all_trade_details_ok=true errors=0 publish_retries=0 sent_per_s=787949.68 completed_per_s=787944.40 drain_us=0.340 peak_inflight=1
accepted: n=20000 p50=2.034 p90=3.226 p99=6.251 p99.9=8.305 max=14.177 us
cancelled: n=20000 p50=0.461 p90=0.531 p99=2.925 p99.9=4.358 max=5.962 us
MISSING_STANDBY ('50400', '50400', '0', '400', 'd6f2dc5a914f5a87')
```
