/* Photo Tool 原型自检（32 项断言）
 *
 * 用法：把本文件内容插到 prototype/index.html 的启动块末尾
 *       （锚点：`requestAnimationFrame(() => { layoutLoupe(); drawHistogram(); });`），
 *       用浏览器打开，结果会写在底部状态栏 / 浮层里（形如「32/32 通过」）。
 * 覆盖：多选、批量打星、色标、四类筛选、列数、框选补充主体（含缩放后的坐标换算）、
 *       多级撤销、存储卡导入计划（体积/分组/跨天拆分）、识别全流程、滑杆读回、
 *       真实直方图 / 剪切蒙版。
 * 只依赖原型自身的全局函数与 $()，不依赖测试框架。
 */
/* __SELFTEST__ */
    const T = [];
    const ok = (n, c) => T.push((c ? "OK " : "FAIL ") + n);
    const report = () => {
      const bad = T.filter(t => t.indexOf("FAIL") === 0 || t.indexOf("THROW") === 0);
      $("sb-status").textContent = `${T.length - bad.length}/${T.length} 通过` + (bad.length ? "  " + bad.join("  ") : "");
      $("toast-text").textContent = bad.length ? bad.join(" | ") : "全部通过 " + T.length + " 项";
      $("action-toast").classList.add("show");
    };
    const autoAdvanceBak = S.autoAdvance; S.autoAdvance = false;
    try {
      S.selection = new Set([0, 1, 2]); updateSelectionVisuals();
      ok("多选=3", $("selected-count").textContent.trim() === "已选 3 张");
      applyRating(3);
      ok("多选评分写入3张", [0, 1, 2].every(i => S.photos[i].rating === 3));
      applyRating(3);
      ok("同星级再按=清除", [0, 1, 2].every(i => S.photos[i].rating === 0));
      S.selection = new Set([0]); S.idx = 0; updateSelectionVisuals();
      applyColor("blue"); ok("色标写入", S.photos[0].color === "blue");
      applyColor("blue"); ok("色标再点清除", S.photos[0].color === null);
      S.photos[0].color = "red";
      resetFilters();
      document.querySelector('.filter-chip[data-flag="pick"]').click();
      ok("筛选入选=4", gridArea.querySelectorAll(".photo-card").length === 4);
      document.querySelector('.filter-chip[data-flag="all"]').click();
      $("chip-burst-best").click(); ok("仅连拍最优帧=3", gridArea.querySelectorAll(".photo-card").length === 3);
      $("chip-burst-best").click();
      document.querySelector(".filter-dot.red").click();
      ok("红标筛选=1", gridArea.querySelectorAll(".photo-card").length === 1);
      document.querySelector(".filter-dot.red").click();
      speciesSel.value = "蓝黄金刚鹦鹉"; speciesSel.dispatchEvent(new Event("change"));
      ok("物种筛选=2图", gridArea.querySelectorAll(".photo-card").length === 2);
      speciesSel.value = "all"; speciesSel.dispatchEvent(new Event("change"));
      colsSel.value = "2"; colsSel.dispatchEvent(new Event("change"));
      ok("列数=2", gridArea.style.gridTemplateColumns.indexOf("repeat(2,") === 0);
      colsSel.value = "4"; colsSel.dispatchEvent(new Event("change"));
      const n0 = photo().subjects.length; commitRegion({ x: .1, y: .1, w: .2, h: .2 });
      ok("框选补充主体", photo().subjects.length === n0 + 1);
      const before = displayName(photo());
      snapshot("自测"); S.photos[0].id = "RENAMED"; undo();
      ok("撤销恢复文件名", displayName(photo()) === before);
      snapshot("自测2"); setDir("TEST_DIR"); undo();
      ok("重命名目录+撤销", S.dirName === "2026-10-14_云南百花岭候鸟群");
      const p1 = planIngest();
      ok("仅RAW=10文件/2组", p1.files.length === 10 && p1.groups.size === 2);
      ok("体积=566.6MB", p1.files.reduce((a, p) => a + p.sizeMB, 0).toFixed(1) === "566.6");
      document.querySelector('input[name="ingest-filter"][value="raw_jpg"]').checked = true;
      ok("RAW+JPG=12文件", planIngest().files.length === 12);
      document.querySelector('input[name="ingest-filter"][value="raw"]').checked = true;
      $("chk-ingest-split-multiday").checked = false;
      ok("关跨天拆分=1组", planIngest().groups.size === 1);
      $("chk-ingest-split-multiday").checked = true;
      $("chk-ingest-keep-filename").checked = false; renderIngestPreview();
      ok("取消保原名→按钮文案变", $("start-ingest-btn").textContent.indexOf("重命名") > 0);
      $("chk-ingest-keep-filename").checked = true; renderIngestPreview();
      ok("无待识别→按钮禁用", $("btn-recognize").disabled === true);
      S.photos.forEach(p => p.status = "none"); updateRecognizeButton();
      ok("待识别10→按钮可用", !$("btn-recognize").disabled && $("btn-recognize").textContent.indexOf("10") > 0);
      startRecognition();
      ok("点识别→全部 running", S.photos.every(p => p.status === "running") && $("btn-recognize").textContent.indexOf("识别中 0/10") >= 0);
      for (let n = 0; n < 10; n++) recognitionStep();
      ok("识别跑完→全部 confirmed", S.photos.every(p => p.status === "confirmed"));
      ok("识别补回物种名", S.photos[3].subjects.length === 1 && S.photos[3].subjects[0].cn === "绿颊锥尾鹦鹉");
      ok("多主体照片仍 3 主体", S.photos[1].subjects.length === 3);
      ok("跑完按钮回到已识别", $("btn-recognize").disabled && $("btn-recognize").textContent.indexOf("全部已识别") > 0);
      S.recog.running = false;
      S.photos = buildInitialCollection(); S.selection = new Set([0]); S.idx = 0;
      sampleCache.clear(); resetFilters(); closeAllModals(); refresh(true); updateRecognizeButton();
      S.photos[0].tone = { exposure: 0.3, contrast: 0, highlights: -15, shadows: 25, saturation: 0 };
      renderInspector();
      ok("滑杆读回参数", $("val-exposure").textContent === "+0.3 EV" && $("val-highlights").textContent === "-15");
      // 直方图/剪切要等像素就绪，放到 load 后
      if (loupeImg.complete && loupeImg.naturalWidth) { pixelChecks(); } else { loupeImg.addEventListener("load", pixelChecks); }
      function pixelChecks() {
        drawHistogram();
        ok("直方图=真实百分比 [" + $("hist-highlight-clip").textContent + "]", $("hist-highlight-clip").textContent.indexOf("%") > 0);
        S.clipMode = "both"; drawClipMask();
        ok("剪切蒙版已绘制", clipCanvas.width > 0 && clipCanvas.style.display === "block");
        ok("直方图 canvas 有像素", $("hist-canvas").width > 0);
        // 缩放后框选坐标仍按图像比例换算（需图片已就绪）
        switchView("loupe"); layoutLoupe();
        imageStage.style.transition = "none";
        S.zoom = { z: 2, x: -40, y: 20 }; applyZoom(imageStage, S.zoom);
        ok("单图盒宽>0 [" + Math.round(imageStage.getBoundingClientRect().width) + "]", imageStage.getBoundingClientRect().width > 0);
        const r = imageStage.getBoundingClientRect();
        const box = regionFromDrag({ x: r.left + r.width * .25, y: r.top + r.height * .25, x1: r.left + r.width * .75, y1: r.top + r.height * .75 });
        ok("缩放2x下框选=0.25/0.5 [x=" + (box ? box.x.toFixed(3) + " w=" + box.w.toFixed(3) : "null") + "]",
          !!box && Math.abs(box.x - .25) < .01 && Math.abs(box.w - .5) < .01);
        // 命中测试：主体框中点应落在图像内部
        const s0 = photo().subjects[0];
        const hit = regionFromDrag({
          x: r.left + r.width * (s0.x + s0.w / 2), y: r.top + r.height * (s0.y + s0.h / 2),
          x1: r.left + r.width * (s0.x + s0.w / 2 + .1), y1: r.top + r.height * (s0.y + s0.h / 2 + .1)
        });
        ok("主体框中心→归一化坐标≈" + (s0.x + s0.w / 2).toFixed(2), !!hit && Math.abs(hit.x - (s0.x + s0.w / 2)) < .02);
        imageStage.style.transition = "";
        S.zoom = { z: 1, x: 0, y: 0 }; applyZoom(imageStage, S.zoom);
        report();
    S.autoAdvance = autoAdvanceBak;
      }
    } catch (e) { T.push("THROW " + e.message); }
    report();
    S.autoAdvance = autoAdvanceBak;
