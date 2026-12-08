import 'package:flutter/material.dart';
import 'package:flutter_hbb/common.dart';
import 'package:flutter_hbb/models/model.dart';
import 'package:flutter_hbb/models/platform_model.dart';
import 'package:get/get.dart';

// Lets the controller stream one window of a Windows peer instead of the whole screen.
void showWindowSelectDialog(FFI ffi) {
  final sessionId = ffi.sessionId;
  final ffiModel = ffi.ffiModel;
  ffiModel.remoteWindows.clear();
  bind.sessionRequestWindowList(sessionId: sessionId);

  ffi.dialogManager.show((setState, close, context) {
    void select(String id) {
      bind.sessionSelectWindow(sessionId: sessionId, window: id);
      close();
    }

    Widget item(String id, String title, String subtitle, IconData icon) {
      final selected = ffiModel.selectedRemoteWindow.value == id;
      return ListTile(
        dense: true,
        leading: Icon(icon, color: selected ? MyTheme.accent : null),
        title: Text(title, maxLines: 1, overflow: TextOverflow.ellipsis),
        subtitle: subtitle.isEmpty
            ? null
            : Text(subtitle, maxLines: 1, overflow: TextOverflow.ellipsis),
        trailing: selected ? Icon(Icons.check, color: MyTheme.accent) : null,
        onTap: () => select(id),
      );
    }

    return CustomAlertDialog(
      title: Text(translate('Select window')),
      content: SizedBox(
        width: 400,
        height: 400,
        child: Obx(() {
          final windows = ffiModel.remoteWindows;
          return ListView(
            children: [
              item('0', translate('Whole screen'), '', Icons.desktop_windows),
              const Divider(),
              if (windows.isEmpty)
                Padding(
                  padding: const EdgeInsets.all(16),
                  child: Center(child: Text(translate('Empty'))),
                ),
              ...windows.map((w) {
                final minimized = w['minimized'] == true;
                final process = w['process_name']?.toString() ?? '';
                return item(
                  w['id']?.toString() ?? '0',
                  w['title']?.toString() ?? '',
                  minimized ? '$process · ${translate('Minimized')}' : process,
                  minimized ? Icons.minimize : Icons.web_asset,
                );
              }),
            ],
          );
        }),
      ),
      actions: [
        dialogButton('Refresh',
            onPressed: () =>
                bind.sessionRequestWindowList(sessionId: sessionId),
            isOutline: true),
        dialogButton('Close', onPressed: close),
      ],
      onCancel: close,
    );
  }, clickMaskDismiss: true, backDismiss: true);
}
